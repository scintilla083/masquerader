//! WalletConnect v2 primitives: relay JWT, key agreement, message envelopes.

use anyhow::{Context, Result, bail};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::Aead};
use ed25519_dalek::{Signer, SigningKey};
use hkdf::Hkdf;
use serde_json::json;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

pub type Key = [u8; 32];

const JWT_TTL_SECS: i64 = 86_400;
const IV_LEN: usize = 12;

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("OS random generator is available");
    bytes
}

pub fn sha256(data: &[u8]) -> Key {
    Sha256::digest(data).into()
}

pub fn parse_key(hex_key: &str) -> Result<Key> {
    let mut key = [0u8; 32];
    hex::decode_to_slice(hex_key, &mut key).context("expected a 32-byte hex key")?;
    Ok(key)
}

/// Signs the JWT that authenticates a client on the relay (did:key, EdDSA).
pub fn relay_jwt(seed: &Key, subject: &str, audience: &str, issued_at: i64) -> String {
    let signer = SigningKey::from_bytes(seed);
    let multicodec = [&[0xed, 0x01], signer.verifying_key().as_bytes().as_slice()].concat();
    let payload = json!({
        "iss": format!("did:key:z{}", bs58::encode(multicodec).into_string()),
        "sub": subject,
        "aud": audience,
        "iat": issued_at,
        "exp": issued_at + JWT_TTL_SECS,
    });
    let header = json!({"alg": "EdDSA", "typ": "JWT"});
    let encode = |part: String| URL_SAFE_NO_PAD.encode(part);
    let data = format!(
        "{}.{}",
        encode(header.to_string()),
        encode(payload.to_string())
    );
    let signature = signer.sign(data.as_bytes());
    format!("{data}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

/// Result of a session key agreement with the proposer.
pub struct SessionKey {
    pub public_key: String,
    pub topic: String,
    pub sym_key: Key,
}

pub fn agree(secret: Key, peer_public: &str) -> Result<SessionKey> {
    let secret = StaticSecret::from(secret);
    let shared = secret.diffie_hellman(&PublicKey::from(parse_key(peer_public)?));
    let mut sym_key = [0u8; 32];
    Hkdf::<Sha256>::new(None, shared.as_bytes())
        .expand(&[], &mut sym_key)
        .expect("32 bytes is a valid HKDF length");
    Ok(SessionKey {
        public_key: hex::encode(PublicKey::from(&secret).as_bytes()),
        topic: hex::encode(sha256(&sym_key)),
        sym_key,
    })
}

/// Type 0 envelope: `0x00 | iv | sealed`.
pub fn seal(key: &Key, iv: [u8; IV_LEN], message: &str) -> String {
    let sealed = ChaCha20Poly1305::new(key.into())
        .encrypt(&iv.into(), message.as_bytes())
        .expect("in-memory encryption cannot fail");
    STANDARD.encode([&[0u8], iv.as_slice(), &sealed].concat())
}

pub fn open(key: &Key, envelope: &str) -> Result<String> {
    let bytes = STANDARD
        .decode(envelope)
        .context("envelope is not base64")?;
    let body = match bytes.first() {
        Some(0) => &bytes[1..],
        // Type 1 carries the sender key, type 2 is plaintext: neither is encrypted with our key.
        Some(kind) => bail!("envelope type {kind} is not supported"),
        None => bail!("empty envelope"),
    };
    if body.len() < IV_LEN {
        bail!("envelope is too short");
    }
    let (iv, sealed) = body.split_at(IV_LEN);
    let plain = ChaCha20Poly1305::new(key.into())
        .decrypt(iv.into(), sealed)
        .map_err(|_| anyhow::anyhow!("envelope cannot be decrypted with the session key"))?;
    String::from_utf8(plain).context("message is not UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_round_trip_and_tamper() {
        let key = [7u8; 32];
        let sealed = seal(&key, [1; 12], "héllo ✓");
        assert_eq!(open(&key, &sealed).unwrap(), "héllo ✓");
        assert!(open(&[8; 32], &sealed).is_err());
        assert!(open(&key, "AA==").is_err());
    }

    /// Reference values were produced by @walletconnect/utils and relay-auth, see tests/reference.mjs.
    #[test]
    fn matches_official_js_sdk() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../tests/vectors.json")).unwrap();
        let text = |name: &str| vectors[name].as_str().unwrap().to_owned();

        let secret = parse_key(&text("secretKey")).unwrap();
        let session = agree(secret, &text("peerPublicKey")).unwrap();
        assert_eq!(session.public_key, text("publicKey"));
        assert_eq!(hex::encode(session.sym_key), text("symKey"));
        assert_eq!(session.topic, text("topic"));
        assert_eq!(
            seal(&session.sym_key, [5; 12], &text("message")),
            text("envelope")
        );
        assert_eq!(
            relay_jwt(
                &[9; 32],
                "sub",
                "wss://relay.walletconnect.org",
                1_700_000_000
            ),
            text("jwt")
        );
    }
}
