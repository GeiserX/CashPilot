//! Bcrypt password hashing and verification compatible with Python 3.x `app/auth.py`.
const BCRYPT_MAX_BYTES: usize = 72;
const BCRYPT_COST: u32 = 12;

/// Precomputed dummy bcrypt hash used to equalize timing when a username is absent.
pub const DUMMY_HASH: &str = "$2b$12$LQv3c1yqBWVHxkd0LHAkCOYz6TtxMQJqhN8/LewY5GyYIeWU7u3oi";

fn truncate_72_bytes(password: &str) -> &[u8] {
    let bytes = password.as_bytes();
    if bytes.len() <= BCRYPT_MAX_BYTES {
        bytes
    } else {
        &bytes[..BCRYPT_MAX_BYTES]
    }
}

/// Hash a password with bcrypt (72-byte UTF-8 truncation, matching `app/auth.py:115`).
pub fn hash_password(password: &str) -> Result<String, bcrypt::BcryptError> {
    bcrypt::hash(truncate_72_bytes(password), BCRYPT_COST)
}

/// Verify a password against a stored bcrypt hash (`$2a$`, `$2b$`, `$2y$`).
pub fn verify_password(password: &str, hashed: &str) -> bool {
    bcrypt::verify(truncate_72_bytes(password), hashed).unwrap_or(false)
}
