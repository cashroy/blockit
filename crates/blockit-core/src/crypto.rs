//! Password hashing (Argon2id).
//!
//! Parameters follow the OWASP minimum for Argon2id (m = 19 MiB, t = 2, p = 1),
//! which is also the `argon2` crate default. Verification reads the parameters
//! from the stored PHC string, so they can be raised later without breaking
//! existing hashes; [`needs_rehash`] tells the caller when to upgrade.
//!
//! Config sealing with DPAPI is a [`crate::platform::SecretStore`]
//! (`crate::dpapi`).

use argon2::{Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version};
use thiserror::Error;
use zeroize::Zeroizing;

/// Shortest password the settings UI accepts.
pub const MIN_PASSWORD_LEN: usize = 6;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("password must be at least {MIN_PASSWORD_LEN} characters")]
    PasswordTooShort,
    #[error("stored hash is malformed or not Argon2id")]
    BadHash,
    #[error("password hashing failed")]
    Hash,
}

fn hasher() -> Argon2<'static> {
    Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::DEFAULT)
}

/// Hash a password into an Argon2id PHC string with a fresh random salt.
pub fn hash_password(password: &str) -> Result<String, CryptoError> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(CryptoError::PasswordTooShort);
    }
    let pw = Zeroizing::new(password.as_bytes().to_vec());
    hasher()
        .hash_password(&pw)
        .map(|h| h.to_string())
        .map_err(|_| CryptoError::Hash)
}

/// Check a password against a stored PHC string. `Ok(false)` = wrong password.
/// Only Argon2id hashes are accepted, so a tampered config can't downgrade.
pub fn verify_password(password: &str, phc: &str) -> Result<bool, CryptoError> {
    let parsed = parse_argon2id(phc)?;
    let pw = Zeroizing::new(password.as_bytes().to_vec());
    Ok(hasher().verify_password(&pw, &parsed).is_ok())
}

/// True if the stored hash uses weaker parameters than this build's default.
pub fn needs_rehash(phc: &str) -> Result<bool, CryptoError> {
    let parsed = parse_argon2id(phc)?;
    let p = Params::try_from(&parsed).map_err(|_| CryptoError::BadHash)?;
    let d = Params::DEFAULT;
    Ok(p.m_cost() < d.m_cost() || p.t_cost() < d.t_cost())
}

fn parse_argon2id(phc: &str) -> Result<PasswordHash, CryptoError> {
    let parsed = PasswordHash::new(phc).map_err(|_| CryptoError::BadHash)?;
    if parsed.algorithm != argon2::ARGON2ID_IDENT {
        return Err(CryptoError::BadHash);
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hash made by the partner website (apps/partner-web/src/secrets.js,
    /// hash-wasm) for an uninstall token: the device must accept it as is.
    #[test]
    fn verifies_hashes_made_by_the_website() {
        let web = "$argon2id$v=19$m=19456,t=2,p=1$pkv7/oGoAnprmb7V4+EJaA$9fXSqGWme4099NcYIncxKCitHnKRdPsDEkrYP0nFKAc";
        assert_eq!(verify_password("ABCD-EFGH-JKMN", web), Ok(true));
        assert_eq!(verify_password("ABCD-EFGH-JKMM", web), Ok(false));
        assert_eq!(needs_rehash(web), Ok(false));
    }

    #[test]
    fn hash_then_verify() {
        let h = hash_password("correct horse").unwrap();
        assert!(h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
        assert_eq!(verify_password("correct horse", &h), Ok(true));
        assert_eq!(verify_password("correct horsf", &h), Ok(false));
        assert_eq!(verify_password("", &h), Ok(false));
        assert_eq!(needs_rehash(&h), Ok(false));
    }

    #[test]
    fn salts_are_unique() {
        assert_ne!(
            hash_password("same pass").unwrap(),
            hash_password("same pass").unwrap()
        );
    }

    #[test]
    fn unicode_password() {
        let h = hash_password("pässwörd🔒").unwrap();
        assert_eq!(verify_password("pässwörd🔒", &h), Ok(true));
        assert_eq!(verify_password("passwörd🔒", &h), Ok(false));
    }

    #[test]
    fn rejects_short_password() {
        assert_eq!(hash_password("12345"), Err(CryptoError::PasswordTooShort));
    }

    #[test]
    fn rejects_garbage_and_other_algorithms() {
        assert_eq!(
            verify_password("whatever", "not a hash"),
            Err(CryptoError::BadHash)
        );
        let argon2i = Argon2::new(Algorithm::Argon2i, Version::V0x13, Params::DEFAULT)
            .hash_password(b"whatever1")
            .unwrap()
            .to_string();
        assert_eq!(
            verify_password("whatever1", &argon2i),
            Err(CryptoError::BadHash)
        );
    }

    #[test]
    fn weak_params_need_rehash() {
        let weak = Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(8 * 1024, 1, 1, None).unwrap(),
        )
        .hash_password(b"password1")
        .unwrap()
        .to_string();
        assert_eq!(verify_password("password1", &weak), Ok(true));
        assert_eq!(needs_rehash(&weak), Ok(true));
    }
}
