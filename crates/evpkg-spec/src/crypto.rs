//! Ed25519 signatures over package archives and repository indexes.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::SpecError;

/// Detached Ed25519 signature envelope for `.evpkg` archives and `repo.json` indexes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedEnvelope {
    pub publisher_pubkey_hex: String,
    pub sha256_hex: String,
    pub signature_hex: String,
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// Of something that is too long to be in memory, and how long it is.
pub fn sha256_read(mut from: impl std::io::Read) -> std::io::Result<([u8; 32], u64)> {
    let mut h = Sha256::new();
    let n = std::io::copy(&mut from, &mut h)?;
    Ok((h.finalize().into(), n))
}

pub fn generate_ed25519_keypair() -> Result<([u8; 32], [u8; 32]), SpecError> {
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed).map_err(|_| SpecError::Crypto("OS CSPRNG failure"))?;
    let sk = SigningKey::from_bytes(&seed);
    let pk = sk.verifying_key().to_bytes();
    Ok((seed, pk))
}

pub fn sign_payload_ed25519(secret_seed: &[u8; 32], payload: &[u8]) -> SignedEnvelope {
    sign_digest_ed25519(secret_seed, &Sha256::digest(payload).into())
}

/// The same for something that is too long to be in memory. `digest`: its SHA-256.
pub fn sign_digest_ed25519(secret_seed: &[u8; 32], digest: &[u8; 32]) -> SignedEnvelope {
    let sk = SigningKey::from_bytes(secret_seed);
    let pk_hex = hex::encode(sk.verifying_key().to_bytes());
    let sig: Signature = sk.sign(digest);
    SignedEnvelope {
        publisher_pubkey_hex: pk_hex,
        sha256_hex: hex::encode(digest),
        signature_hex: hex::encode(sig.to_bytes()),
    }
}

pub fn verify_payload_ed25519(payload: &[u8], envelope: &SignedEnvelope, pinned_pubkey_hex: Option<&str>) -> Result<(), SpecError> {
    verify_digest_ed25519(&Sha256::digest(payload).into(), envelope, pinned_pubkey_hex)
}

/// `digest`: the SHA-256 of what has arrived.
pub fn verify_digest_ed25519(digest: &[u8; 32], envelope: &SignedEnvelope, pinned_pubkey_hex: Option<&str>) -> Result<(), SpecError> {
    if let Some(pinned) = pinned_pubkey_hex
        && !pinned.eq_ignore_ascii_case(&envelope.publisher_pubkey_hex)
    {
        return Err(SpecError::Crypto("publisher public key does not match TOFU/official pin"));
    }
    let pk_raw = hex::decode(&envelope.publisher_pubkey_hex)
        .map_err(|_| SpecError::Crypto("invalid pubkey hex"))?;
    let pk_arr: [u8; 32] = pk_raw
        .try_into()
        .map_err(|_| SpecError::Crypto("Ed25519 pubkey must be 32 bytes"))?;
    let sig_raw = hex::decode(&envelope.signature_hex)
        .map_err(|_| SpecError::Crypto("invalid signature hex"))?;
    let sig_arr: [u8; 64] = sig_raw
        .try_into()
        .map_err(|_| SpecError::Crypto("Ed25519 signature must be 64 bytes"))?;

    if !hex::encode(digest).eq_ignore_ascii_case(&envelope.sha256_hex) {
        return Err(SpecError::Crypto("SHA-256 digest mismatch"));
    }

    let vk = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|_| SpecError::Crypto("malformed Ed25519 public key"))?;
    let sig = Signature::from_bytes(&sig_arr);
    vk.verify(digest, &sig)
        .map_err(|_| SpecError::Crypto("Ed25519 signature verification failed"))
}

/// Statement signed with the *old* key that an app now belongs to a new one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyTransfer {
    pub old_pubkey_hex: String,
    pub signature: SignedEnvelope,
}

fn transfer_payload(app_id: &str, new_pubkey_hex: &str) -> Vec<u8> {
    format!("evuios-key-transfer/v1\n{app_id}\n{}", new_pubkey_hex.to_ascii_lowercase()).into_bytes()
}

pub fn sign_key_transfer(old_seed: &[u8; 32], app_id: &str, new_pubkey_hex: &str) -> KeyTransfer {
    let signature = sign_payload_ed25519(old_seed, &transfer_payload(app_id, new_pubkey_hex));
    KeyTransfer { old_pubkey_hex: signature.publisher_pubkey_hex.clone(), signature }
}

impl KeyTransfer {
    /// True when the owner of `old_pubkey_hex` handed `app_id` over to `new_pubkey_hex`.
    pub fn is_valid(&self, app_id: &str, new_pubkey_hex: &str) -> bool {
        verify_payload_ed25519(&transfer_payload(app_id, new_pubkey_hex), &self.signature, Some(&self.old_pubkey_hex)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_covers_the_payload_and_the_pinned_key() {
        let (seed, pk) = generate_ed25519_keypair().unwrap();
        let env = sign_payload_ed25519(&seed, b"archive");
        verify_payload_ed25519(b"archive", &env, Some(&hex::encode(pk))).unwrap();
        assert!(verify_payload_ed25519(b"tampered", &env, None).is_err());
        assert!(verify_payload_ed25519(b"archive", &env, Some(&hex::encode([7; 32]))).is_err());
    }

    #[test]
    fn a_key_transfer_is_bound_to_one_app_and_one_new_key() {
        let new_key = hex::encode(SigningKey::from_bytes(&[2; 32]).verifying_key().to_bytes());
        let t = sign_key_transfer(&[1; 32], "community.demo", &new_key);
        assert!(t.is_valid("community.demo", &new_key));
        assert!(!t.is_valid("community.other", &new_key));
        assert!(!t.is_valid("community.demo", &t.old_pubkey_hex));
    }
}
