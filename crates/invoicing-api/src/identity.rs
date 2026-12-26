//! Issuer credentials for the offline beta preflight. Nothing here uses the network.
//!
//! Errors are fixed messages: they never carry a value, a path or a library error.
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::Path,
};

use invoicing_core::valid_ruc;
use invoicing_signing::{Certificate, SigningError};
use jiff::Timestamp;

const MAX_TEXT_BYTES: u64 = 1024;
const MAX_PKCS12_BYTES: u64 = 256 * 1024;
const MAX_USER_CHARS: usize = 32;
const MAX_PASSWORD_CHARS: usize = 128;

const BAD_DIRECTORY: &str = "identity directory is missing or is not a real directory";
const OPEN_DIRECTORY: &str = "identity directory must not be writable by group or others";
const UNREADABLE: &str = "an identity file is missing or cannot be read safely";
const NOT_REGULAR: &str = "every identity file must be a regular file";
const EXPOSED: &str = "identity files must not be accessible by group or others";
const BAD_SIZE: &str = "an identity file is empty or too large";
const BAD_TEXT: &str = "an identity text file is not valid UTF-8";
const BAD_RUC: &str = "identity RUC is not valid";
const BAD_USER: &str = "identity user must be only the alphanumeric suffix, without the RUC";
const BAD_PASSWORD: &str = "identity password has an unsupported format";
const BAD_SIGNING_PASSWORD: &str = "signing password has an unsupported format";
const BAD_CERTIFICATE: &str = "signing certificate or its password is not valid";
const NOT_YET_VALID: &str = "signing certificate is not valid yet";
const EXPIRED: &str = "signing certificate has expired";

/// Deliberately has no `Debug`, `Clone` or serialization, since it holds secrets.
pub struct BetaIdentity {
    ruc: String,
    username: String,
    password: String,
    certificate: Certificate,
}

impl BetaIdentity {
    /// Reads `ruc`, `user`, `password`, `signing.p12` and `signing.password`
    /// from `dir`. Text files may end with one line break.
    pub fn load(dir: &Path) -> Result<Self, &'static str> {
        check_directory(dir)?;

        let ruc = read_text(dir, "ruc")?;
        if !valid_ruc(&ruc) {
            return Err(BAD_RUC);
        }
        let user = read_text(dir, "user")?;
        if !valid_user(&user, &ruc) {
            return Err(BAD_USER);
        }
        let password = read_text(dir, "password")?;
        if !(1..=MAX_PASSWORD_CHARS).contains(&password.len())
            || !password.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(BAD_PASSWORD);
        }
        let signing_password = read_text(dir, "signing.password")?;
        if !(1..=MAX_PASSWORD_CHARS).contains(&signing_password.chars().count())
            || signing_password.chars().any(char::is_control)
        {
            return Err(BAD_SIGNING_PASSWORD);
        }

        let pkcs12 = read_file(dir, "signing.p12", MAX_PKCS12_BYTES)?;
        let certificate =
            Certificate::from_pkcs12(&pkcs12, &signing_password).map_err(|_| BAD_CERTIFICATE)?;
        certificate
            .check_validity(Timestamp::now())
            .map_err(|err| match err {
                SigningError::Expired(_) => EXPIRED,
                SigningError::NotYetValid(_) => NOT_YET_VALID,
                _ => BAD_CERTIFICATE,
            })?;

        Ok(Self {
            username: format!("{ruc}{user}"),
            ruc,
            password,
            certificate,
        })
    }

    pub fn ruc(&self) -> &str {
        &self.ruc
    }

    pub fn certificate(&self) -> &Certificate {
        &self.certificate
    }

    /// The RUC followed by the user suffix.
    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn password(&self) -> &str {
        &self.password
    }
}

fn valid_user(user: &str, ruc: &str) -> bool {
    (1..=MAX_USER_CHARS).contains(&user.len())
        && user.bytes().all(|b| b.is_ascii_alphanumeric())
        && !user.starts_with(ruc)
}

fn check_directory(dir: &Path) -> Result<(), &'static str> {
    let metadata = fs::symlink_metadata(dir).map_err(|_| BAD_DIRECTORY)?;
    if !metadata.is_dir() {
        return Err(BAD_DIRECTORY);
    }
    // Anyone who can write here could replace the files.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o022 != 0 {
            return Err(OPEN_DIRECTORY);
        }
    }
    Ok(())
}

fn read_text(dir: &Path, name: &str) -> Result<String, &'static str> {
    let mut text =
        String::from_utf8(read_file(dir, name, MAX_TEXT_BYTES)?).map_err(|_| BAD_TEXT)?;
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    Ok(text)
}

fn read_file(dir: &Path, name: &str, limit: u64) -> Result<Vec<u8>, &'static str> {
    let file = open(&dir.join(name))?;
    // Checked on the open handle, so the file cannot be swapped in between.
    let metadata = file.metadata().map_err(|_| UNREADABLE)?;
    if !metadata.is_file() {
        return Err(NOT_REGULAR);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0 {
            return Err(EXPOSED);
        }
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(BAD_SIZE);
    }
    Ok(bytes)
}

#[cfg(unix)]
fn open(path: &Path) -> Result<File, &'static str> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        // Without O_NONBLOCK, opening a FIFO would wait for a writer.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| UNREADABLE)
}

/// Best effort: the check and the open are separate steps here.
#[cfg(not(unix))]
fn open(path: &Path) -> Result<File, &'static str> {
    if !fs::symlink_metadata(path)
        .map_err(|_| UNREADABLE)?
        .is_file()
    {
        return Err(NOT_REGULAR);
    }
    OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|_| UNREADABLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const RUC: &str = "20123456786";

    /// Synthetic files that are all well formed except for the PKCS#12.
    fn fixture() -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, content) in [
            ("ruc", RUC),
            ("user", "TESTUSER"),
            ("password", "synthetic-password"),
            ("signing.password", "synthetic signing password"),
            ("signing.p12", "not a PKCS#12 file"),
        ] {
            write(&dir, name, content.as_bytes());
        }
        dir
    }

    fn write(dir: &TempDir, name: &str, content: &[u8]) {
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        #[cfg(unix)]
        set_mode(&path, 0o600);
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// `BetaIdentity` has no `Debug`, so `unwrap_err` is not available.
    fn load_error(dir: &Path) -> &'static str {
        BetaIdentity::load(dir).err().expect("load must fail")
    }

    #[test]
    fn malformed_pkcs12_is_rejected_after_valid_credentials() {
        assert_eq!(load_error(fixture().path()), BAD_CERTIFICATE);
    }

    #[test]
    fn every_file_is_required() {
        for name in ["ruc", "user", "password", "signing.p12", "signing.password"] {
            let dir = fixture();
            fs::remove_file(dir.path().join(name)).unwrap();
            assert_eq!(load_error(dir.path()), UNREADABLE, "{name}");
        }
    }

    #[test]
    fn malformed_values_are_rejected() {
        let long_user = "A".repeat(MAX_USER_CHARS + 1);
        let long_password = "x".repeat(MAX_PASSWORD_CHARS + 1);
        for (name, content, expected) in [
            ("ruc", "20123456787", BAD_RUC),
            ("ruc", "2012345678", BAD_RUC),
            ("ruc", " 20123456786", BAD_RUC),
            ("ruc", "20123456786\n\n", BAD_RUC),
            ("user", "\n", BAD_USER),
            ("user", "TEST USER", BAD_USER),
            ("user", "20123456786TESTUSER", BAD_USER),
            ("user", long_user.as_str(), BAD_USER),
            ("password", "\n", BAD_PASSWORD),
            ("password", "with space", BAD_PASSWORD),
            ("password", "contrase\u{f1}a", BAD_PASSWORD),
            ("password", long_password.as_str(), BAD_PASSWORD),
            ("signing.password", "\n", BAD_SIGNING_PASSWORD),
            ("signing.password", "a\0b", BAD_SIGNING_PASSWORD),
            (
                "signing.password",
                long_password.as_str(),
                BAD_SIGNING_PASSWORD,
            ),
        ] {
            let dir = fixture();
            write(&dir, name, content.as_bytes());
            assert_eq!(load_error(dir.path()), expected, "{name}: {content:?}");
        }
    }

    #[test]
    fn empty_oversized_and_binary_files_are_rejected() {
        for (name, content, expected) in [
            ("ruc", Vec::new(), BAD_SIZE),
            (
                "password",
                vec![b'x'; MAX_TEXT_BYTES as usize + 1],
                BAD_SIZE,
            ),
            ("signing.p12", Vec::new(), BAD_SIZE),
            (
                "signing.p12",
                vec![0; MAX_PKCS12_BYTES as usize + 1],
                BAD_SIZE,
            ),
            ("user", vec![0xff, 0xfe], BAD_TEXT),
        ] {
            let dir = fixture();
            write(&dir, name, &content);
            assert_eq!(load_error(dir.path()), expected, "{name}");
        }
    }

    #[test]
    fn at_most_one_line_break_is_removed() {
        let dir = fixture();
        for (content, expected) in [
            ("a", "a"),
            ("a\n", "a"),
            ("a\r\n", "a"),
            ("a\n\n", "a\n"),
            ("a\r", "a\r"),
        ] {
            write(&dir, "user", content.as_bytes());
            assert_eq!(read_text(dir.path(), "user").unwrap(), expected);
        }
    }

    #[test]
    fn directory_must_exist_and_be_a_directory() {
        let dir = fixture();
        assert_eq!(load_error(&dir.path().join("missing")), BAD_DIRECTORY);
        assert_eq!(load_error(&dir.path().join("ruc")), BAD_DIRECTORY);
    }

    #[cfg(unix)]
    #[test]
    fn files_open_to_group_or_others_are_rejected() {
        for name in ["ruc", "user", "password", "signing.p12", "signing.password"] {
            for mode in [0o640, 0o604, 0o620] {
                let dir = fixture();
                set_mode(&dir.path().join(name), mode);
                assert_eq!(load_error(dir.path()), EXPOSED, "{name} {mode:o}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn directory_writable_by_others_is_rejected() {
        for mode in [0o720, 0o702] {
            let dir = fixture();
            set_mode(dir.path(), mode);
            assert_eq!(load_error(dir.path()), OPEN_DIRECTORY, "{mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        use std::os::unix::fs::symlink;
        let dir = fixture();
        let other = tempfile::tempdir().unwrap();

        let linked_dir = other.path().join("linked");
        symlink(dir.path(), &linked_dir).unwrap();
        assert_eq!(load_error(&linked_dir), BAD_DIRECTORY);

        let password = dir.path().join("password");
        let target = other.path().join("target");
        fs::rename(&password, &target).unwrap();
        symlink(&target, &password).unwrap();
        assert_eq!(load_error(dir.path()), UNREADABLE);
    }

    #[cfg(unix)]
    #[test]
    fn non_regular_files_are_rejected() {
        let dir = fixture();
        let path = dir.path().join("password");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(load_error(dir.path()), NOT_REGULAR);
    }
}
