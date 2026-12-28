pub mod bcrypt;
pub mod local_credential;

pub use bcrypt::*;
pub use local_credential::*;

pub fn random_bytes<const N: usize>() -> std::io::Result<[u8; N]> {
    let mut bytes = [0; N];
    #[cfg(unix)]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    }
    #[cfg(not(unix))]
    for chunk in bytes.chunks_mut(6) {
        // Skip the fixed UUID version and variant bits.
        chunk.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..chunk.len()]);
    }
    Ok(bytes)
}

/// Passwords outside the HTTP token alphabet travel only in hello.auth.
pub fn bearer_headers(password: Option<&str>) -> Option<[(&'static str, String); 2]> {
    let token = password.filter(|s| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    })?;
    Some([
        ("authorization", format!("Bearer {token}")),
        ("sec-websocket-protocol", format!("paseo.bearer.{token}")),
    ])
}
