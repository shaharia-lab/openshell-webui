//! PKCE S256 (RFC 7636).

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

/// A verifier and its challenge. No `Debug`: the verifier is a secret.
#[allow(dead_code)] // used by the flow store (next change)
pub(crate) struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

/// A fresh verifier (32 random bytes, unpadded base64url) and its challenge.
#[allow(dead_code)]
pub(crate) fn pkce() -> Pkce {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = challenge_for(&verifier);
    Pkce { verifier, challenge }
}

/// The S256 challenge: unpadded base64url of sha256(verifier).
pub fn challenge_for(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc7636_appendix_b() {
        assert_eq!(
            challenge_for("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn verifiers_are_43_char_unpadded_base64url_and_unique() {
        let a = pkce();
        let b = pkce();
        for p in [&a, &b] {
            assert_eq!(p.verifier.len(), 43);
            assert!(p.verifier.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
            assert_eq!(p.challenge, challenge_for(&p.verifier));
            assert_eq!(p.challenge.len(), 43);
        }
        assert_ne!(a.verifier, b.verifier);
    }
}
