use crate::AirPlayError;
use aes::cipher::{KeyIvInit, StreamCipher};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::path::Path;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;

#[derive(Serialize, Deserialize)]
struct PersistedIdentity {
    secret_key_hex: String,
    mac_address: String,
    device_uuid: String,
}

/// Persistent Ed25519 identity advertised in AirPlay mDNS `pk` TXT record.
#[derive(Clone)]
pub struct AirPlayIdentity {
    pub mac_address: String,
    pub device_uuid: String,
    signing_key: SigningKey,
}

impl AirPlayIdentity {
    /// Loads an existing stable AirPlay identity from disk or creates and saves a new one.
    ///
    /// Keeping MAC address and Ed25519 key persistent prevents iOS from caching stale receiver credentials.
    pub fn load_or_generate(path: &Path) -> Self {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(saved) = serde_json::from_str::<PersistedIdentity>(&raw) {
                if let Ok(bytes) = hex::decode(&saved.secret_key_hex) {
                    if bytes.len() == 32 {
                        let mut sk = [0u8; 32];
                        sk.copy_from_slice(&bytes);
                        return Self {
                            mac_address: saved.mac_address,
                            device_uuid: saved.device_uuid,
                            signing_key: SigningKey::from_bytes(&sk),
                        };
                    }
                }
            }
        }

        let generated = Self::generate();
        let persisted = PersistedIdentity {
            secret_key_hex: hex::encode(generated.signing_key.to_bytes()),
            mac_address: generated.mac_address.clone(),
            device_uuid: generated.device_uuid.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&persisted) {
            let _ = std::fs::write(path, json);
        }
        generated
    }

    /// Generates a fresh RFC-4122-style identity and Ed25519 keypair for the AirPlay receiver.
    pub fn generate() -> Self {
        let mut rng = OsRng;
        let signing_key = SigningKey::generate(&mut rng);
        let pub_bytes = signing_key.verifying_key().to_bytes();

        // Derive a deterministic locally-administered unicast MAC from the public key.
        let mac_bytes = [
            (pub_bytes[0] & 0xFE) | 0x02,
            pub_bytes[1],
            pub_bytes[2],
            pub_bytes[3],
            pub_bytes[4],
            pub_bytes[5],
        ];
        let mac_address = format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            mac_bytes[0], mac_bytes[1], mac_bytes[2], mac_bytes[3], mac_bytes[4], mac_bytes[5]
        );
        let device_uuid = format!(
            "{}-{}-{}-{}-{}",
            hex::encode(&pub_bytes[0..4]),
            hex::encode(&pub_bytes[4..6]),
            hex::encode(&pub_bytes[6..8]),
            hex::encode(&pub_bytes[8..10]),
            hex::encode(&pub_bytes[10..16]),
        );

        Self {
            mac_address,
            device_uuid,
            signing_key,
        }
    }

    pub fn mac_without_colons(&self) -> String {
        self.mac_address.replace(':', "")
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    pub fn public_key_hex(&self) -> String {
        hex::encode(self.public_key_bytes())
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Signature {
        self.signing_key.sign(message)
    }
}

/// Mixes the FairPlay-decrypted 16-byte `aeskey` with the 32-byte Curve25519 `ecdh_secret`
/// from `/pair-verify` as required by iOS 9–18+ AirPlay Screen Mirroring.
pub fn mix_aes_key_with_ecdh(aeskey: &[u8; 16], ecdh_secret: &[u8; 32]) -> [u8; 16] {
    let mut hasher = Sha512::new();
    hasher.update(aeskey);
    hasher.update(ecdh_secret);
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// Session key material handed from RTSP `SETUP 2` to the TCP mirroring receiver on port 7100.
#[derive(Debug, Clone, Copy)]
pub struct MirrorStreamKeyMaterial {
    pub eaeskey: [u8; 16],
    pub stream_connection_id: u64,
}

/// Stateful AirPlay `/pair-setup` & `/pair-verify` cryptographic handshake handler.
pub struct AirPlayPairingState {
    identity: AirPlayIdentity,
    client_ed25519_pub: Option<[u8; 32]>,
    client_ecdh_pub: Option<[u8; 32]>,
    server_ecdh_pub: Option<[u8; 32]>,
    shared_secret: Option<[u8; 32]>,
    aes_cipher: Option<Aes128Ctr>,
    pub verified: bool,
}

impl AirPlayPairingState {
    pub fn new(identity: AirPlayIdentity) -> Self {
        Self {
            identity,
            client_ed25519_pub: None,
            client_ecdh_pub: None,
            server_ecdh_pub: None,
            shared_secret: None,
            aes_cipher: None,
            verified: false,
        }
    }

    /// Handles `POST /pair-setup`: returns the receiver's 32-byte Ed25519 public key.
    pub fn handle_pair_setup(&self) -> Vec<u8> {
        self.identity.public_key_bytes().to_vec()
    }

    /// Handles `POST /pair-verify` Phase 1 (68 bytes) and Phase 2 (68 bytes).
    pub fn handle_pair_verify(&mut self, body: &[u8]) -> Result<Vec<u8>, AirPlayError> {
        if body.len() < 4 {
            return Err(AirPlayError::Crypto(
                "pair-verify payload shorter than 4 bytes".into(),
            ));
        }

        match body[0] {
            1 => {
                // Phase 1: [0x01, 0x00, 0x00, 0x00] || client_ecdh_pub (32B) || client_ed25519_pub (32B)
                if body.len() < 68 {
                    return Err(AirPlayError::Crypto(format!(
                        "pair-verify phase 1 expected 68 bytes, got {}",
                        body.len()
                    )));
                }
                let mut client_ecdh_bytes = [0u8; 32];
                client_ecdh_bytes.copy_from_slice(&body[4..36]);
                let mut client_ed_bytes = [0u8; 32];
                client_ed_bytes.copy_from_slice(&body[36..68]);

                let server_secret = StaticSecret::random_from_rng(OsRng);
                let server_ecdh_pub = X25519PublicKey::from(&server_secret);
                let client_ecdh_pub = X25519PublicKey::from(client_ecdh_bytes);
                let shared = server_secret.diffie_hellman(&client_ecdh_pub);

                let (aes_key, aes_iv) = derive_pair_verify_aes(shared.as_bytes());
                let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());

                // Sign server_ecdh_pub || client_ecdh_pub using receiver Ed25519 key.
                let mut transcript = Vec::with_capacity(64);
                transcript.extend_from_slice(server_ecdh_pub.as_bytes());
                transcript.extend_from_slice(&client_ecdh_bytes);
                let mut sig_bytes = self.identity.sign(&transcript).to_bytes();
                cipher.apply_keystream(&mut sig_bytes);

                self.client_ed25519_pub = Some(client_ed_bytes);
                self.client_ecdh_pub = Some(client_ecdh_bytes);
                self.server_ecdh_pub = Some(*server_ecdh_pub.as_bytes());
                self.shared_secret = Some(*shared.as_bytes());
                self.aes_cipher = Some(cipher);

                let mut resp = Vec::with_capacity(96);
                resp.extend_from_slice(server_ecdh_pub.as_bytes());
                resp.extend_from_slice(&sig_bytes);
                Ok(resp)
            }
            0 => {
                // Phase 2: [0x00, 0x00, 0x00, 0x00] || encrypted_client_sig (64B)
                if body.len() < 68 {
                    return Err(AirPlayError::Crypto(
                        "pair-verify phase 2 expected 68 bytes".into(),
                    ));
                }
                let Some(mut cipher) = self.aes_cipher.take() else {
                    return Err(AirPlayError::Crypto(
                        "pair-verify phase 2 received before phase 1".into(),
                    ));
                };
                let (Some(client_ed), Some(client_ecdh), Some(server_ecdh)) = (
                    self.client_ed25519_pub,
                    self.client_ecdh_pub,
                    self.server_ecdh_pub,
                ) else {
                    return Err(AirPlayError::Crypto("missing phase 1 pairing keys".into()));
                };

                let mut client_sig_bytes = [0u8; 64];
                client_sig_bytes.copy_from_slice(&body[4..68]);
                cipher.apply_keystream(&mut client_sig_bytes);

                let verifying_key = VerifyingKey::from_bytes(&client_ed)
                    .map_err(|e| AirPlayError::Crypto(format!("invalid client Ed25519 key: {e}")))?;
                let sig = Signature::from_bytes(&client_sig_bytes);

                let mut transcript = Vec::with_capacity(64);
                transcript.extend_from_slice(&client_ecdh);
                transcript.extend_from_slice(&server_ecdh);

                verifying_key
                    .verify(&transcript, &sig)
                    .map_err(|e| AirPlayError::Crypto(format!("client signature invalid: {e}")))?;

                self.verified = true;
                Ok(Vec::new())
            }
            flag => Err(AirPlayError::Crypto(format!(
                "unknown pair-verify flag: {flag}"
            ))),
        }
    }

    pub fn shared_secret(&self) -> Option<[u8; 32]> {
        self.shared_secret
    }
}

/// Derives the AES-128-CTR key and IV used in AirPlay `/pair-verify`.
fn derive_pair_verify_aes(shared_secret: &[u8; 32]) -> ([u8; 16], [u8; 16]) {
    let mut key_hash = Sha512::new();
    key_hash.update(b"Pair-Verify-AES-Key");
    key_hash.update(shared_secret);
    let key_digest = key_hash.finalize();

    let mut iv_hash = Sha512::new();
    iv_hash.update(b"Pair-Verify-AES-IV");
    iv_hash.update(shared_secret);
    let iv_digest = iv_hash.finalize();

    let mut key = [0u8; 16];
    let mut iv = [0u8; 16];
    key.copy_from_slice(&key_digest[..16]);
    iv.copy_from_slice(&iv_digest[..16]);
    (key, iv)
}

/// Continuous AES-128-CTR decryptor for AirPlay Screen Mirroring video NAL streams (port 7100).
pub struct MirrorStreamDecryptor {
    cipher: Aes128Ctr,
}

impl MirrorStreamDecryptor {
    /// Derives the AirPlay mirroring stream key and IV from `eaeskey` and `streamConnectionID`.
    pub fn from_stream_connection(eaeskey: &[u8; 16], stream_connection_id: u64) -> Self {
        let mut h_key = Sha512::new();
        h_key.update(format!("AirPlayStreamKey{stream_connection_id}").as_bytes());
        h_key.update(eaeskey);
        let key_digest = h_key.finalize();

        let mut h_iv = Sha512::new();
        h_iv.update(format!("AirPlayStreamIV{stream_connection_id}").as_bytes());
        h_iv.update(eaeskey);
        let iv_digest = h_iv.finalize();

        let mut key = [0u8; 16];
        let mut iv = [0u8; 16];
        key.copy_from_slice(&key_digest[..16]);
        iv.copy_from_slice(&iv_digest[..16]);

        Self {
            cipher: Aes128Ctr::new(&key.into(), &iv.into()),
        }
    }

    pub fn decrypt_in_place(&mut self, data: &mut [u8]) {
        self.cipher.apply_keystream(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_verify_phase1_and_phase2_succeed_with_valid_client() {
        let server_id = AirPlayIdentity::generate();
        let mut server = AirPlayPairingState::new(server_id.clone());

        let client_ed = SigningKey::generate(&mut OsRng);
        let client_ecdh_secret = StaticSecret::random_from_rng(OsRng);
        let client_ecdh_pub = X25519PublicKey::from(&client_ecdh_secret);

        let mut p1_req = vec![1u8, 0, 0, 0];
        p1_req.extend_from_slice(client_ecdh_pub.as_bytes());
        p1_req.extend_from_slice(client_ed.verifying_key().as_bytes());

        let p1_resp = server.handle_pair_verify(&p1_req).expect("phase 1 ok");
        assert_eq!(p1_resp.len(), 96);

        let mut server_ecdh_bytes = [0u8; 32];
        server_ecdh_bytes.copy_from_slice(&p1_resp[..32]);
        let server_ecdh_pub = X25519PublicKey::from(server_ecdh_bytes);
        let shared = client_ecdh_secret.diffie_hellman(&server_ecdh_pub);

        let (aes_key, aes_iv) = derive_pair_verify_aes(shared.as_bytes());
        let mut client_cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());

        let mut server_sig = [0u8; 64];
        server_sig.copy_from_slice(&p1_resp[32..96]);
        client_cipher.apply_keystream(&mut server_sig);
        let mut server_transcript = Vec::new();
        server_transcript.extend_from_slice(&server_ecdh_bytes);
        server_transcript.extend_from_slice(client_ecdh_pub.as_bytes());
        let server_vk = VerifyingKey::from_bytes(&server_id.public_key_bytes()).unwrap();
        server_vk
            .verify(&server_transcript, &Signature::from_bytes(&server_sig))
            .expect("server signature valid");

        let mut client_transcript = Vec::new();
        client_transcript.extend_from_slice(client_ecdh_pub.as_bytes());
        client_transcript.extend_from_slice(&server_ecdh_bytes);
        let mut client_sig = client_ed.sign(&client_transcript).to_bytes();
        client_cipher.apply_keystream(&mut client_sig);

        let mut p2_req = vec![0u8, 0, 0, 0];
        p2_req.extend_from_slice(&client_sig);

        server.handle_pair_verify(&p2_req).expect("phase 2 ok");
        assert!(server.verified);
    }

    #[test]
    fn mirror_stream_decryptor_preserves_ctr_stream_across_unaligned_chunks() {
        let key = mix_aes_key_with_ecdh(&[0x42u8; 16], &[0x24u8; 32]);
        let conn_id = 123456789u64;
        let mut enc = MirrorStreamDecryptor::from_stream_connection(&key, conn_id);
        let mut dec = MirrorStreamDecryptor::from_stream_connection(&key, conn_id);

        let original = b"H264_AVCC_MIRROR_FRAME_PAYLOAD_NON_BLOCK_ALIGNED_12345";
        let mut buf = original.to_vec();
        enc.decrypt_in_place(&mut buf);
        // Decrypt in two unaligned chunks (7 bytes + rest), matching multi-packet video streams.
        dec.decrypt_in_place(&mut buf[..7]);
        dec.decrypt_in_place(&mut buf[7..]);
        assert_eq!(&buf, original);
    }
}
