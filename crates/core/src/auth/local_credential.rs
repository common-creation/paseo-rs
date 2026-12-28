use std::fs;
use std::path::{Path, PathBuf};

pub const LOCAL_CREDENTIAL_FILE: &str = "local-credential";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn local_credential_path(paseo_home: &Path) -> PathBuf {
    paseo_home.join(LOCAL_CREDENTIAL_FILE)
}

/// The token with which a daemon before the owner endpoint let the programs of this user in.
/// This one neither writes nor takes it.
pub fn read_local_credential(paseo_home: &Path) -> Option<String> {
    let contents = fs::read_to_string(local_credential_path(paseo_home)).ok()?;
    let token = contents.trim();
    (token.len() == 43 && token.bytes().all(|b| URL.contains(&b))).then(|| token.to_owned())
}

pub fn tokens_equal(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= std::hint::black_box(x ^ y);
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    #[test]
    fn validation() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        let path = local_credential_path(home);
        let token = format!("{}-_", "A".repeat(41));
        fs::write(&path, format!("  {token}\n"))?;
        assert_eq!(read_local_credential(home), Some(token));
        for bad in ["a".repeat(42), "a".repeat(44), "=".repeat(43)] {
            fs::write(&path, bad)?;
            assert_eq!(read_local_credential(home), None);
        }
        assert!(tokens_equal("ab", "ab"));
        assert!(!tokens_equal("ab", "abc"));
        Ok(())
    }
}
