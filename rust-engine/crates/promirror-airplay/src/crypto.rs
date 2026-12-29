//! Pure-Rust AirPlay cryptography:
//! - Persistent Ed25519 receiver identity (`POST /pair-setup`)
//! - Ephemeral X25519 ECDH + SHA-512 KDF + AES-128-CTR (`POST /pair-verify` Step 1 & Step 2)
//! - AirPlay Mirroring video stream cipher (`AirPlayStreamKey` / `AirPlayStreamIV` AES-128-CTR)
//! - Clean `FairPlayProvider` boundary trait for `POST /fp-setup` and `ekey` decryption

use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand_core::OsRng;
use sha2::{Digest, Sha512};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519Secret};

type Aes128Ctr = ctr::Ctr128BE<Aes128>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CryptoError {
    InvalidLength { expected: usize, got: usize },
    InvalidOpcode(u8),
    MissingPhase1State,
    InvalidClientKey,
    SignatureVerificationFailed,
}

/// Persistent Ed25519 receiver identity advertised via `pk` in mDNS TXT & `GET /info`.
#[derive(Clone)]
pub struct ServerIdentity {
    signing_key: SigningKey,
}

impl ServerIdentity {
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        rand_core::RngCore::fill_bytes(&mut OsRng, &mut seed);
        Self {
            signing_key: SigningKey::from_bytes(&seed),
        }
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(&seed),
        }
    }

    pub fn seed_bytes(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }
}

/// Per-connection AirPlay pairing session state (strictly isolated per TCP client).
pub struct SessionCrypto {
    identity: ServerIdentity,
    client_ed_pub: Option<[u8; 32]>,
    server_x_pub: Option<[u8; 32]>,
    client_x_pub: Option<[u8; 32]>,
    shared_secret: Option<[u8; 32]>,
    verify_aes_key: Option<[u8; 16]>,
    verify_aes_iv: Option<[u8; 16]>,
    paired: bool,
}

impl SessionCrypto {
    pub fn new(identity: ServerIdentity) -> Self {
        Self {
            identity,
            client_ed_pub: None,
            server_x_pub: None,
            client_x_pub: None,
            shared_secret: None,
            verify_aes_key: None,
            verify_aes_iv: None,
            paired: false,
        }
    }

    pub fn is_paired(&self) -> bool {
        self.paired
    }

    pub fn shared_secret(&self) -> Option<&[u8; 32]> {
        self.shared_secret.as_ref()
    }

    /// Handles `POST /pair-setup` (32-byte client Ed25519 PK -> 32-byte server Ed25519 PK).
    pub fn handle_pair_setup(&mut self, req: &[u8]) -> Result<[u8; 32], CryptoError> {
        if req.len() != 32 {
            return Err(CryptoError::InvalidLength {
                expected: 32,
                got: req.len(),
            });
        }
        let mut client_pk = [0u8; 32];
        client_pk.copy_from_slice(req);
        self.client_ed_pub = Some(client_pk);
        Ok(self.identity.public_key_bytes())
    }

    /// Handles `POST /pair-verify`:
    /// - Phase 1 (`req[0] == 0x01`, 68 bytes): returns 96-byte `(server_x_pk || enc_sig)`.
    /// - Phase 2 (`req[0] == 0x00`, 68 bytes): verifies client signature and returns empty body.
    pub fn handle_pair_verify(&mut self, req: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if req.len() < 4 {
            return Err(CryptoError::InvalidLength {
                expected: 68,
                got: req.len(),
            });
        }
        match req[0] {
            0x01 => self.handle_pair_verify_step1(req),
            0x00 => self.handle_pair_verify_step2(req),
            other => Err(CryptoError::InvalidOpcode(other)),
        }
    }

    fn handle_pair_verify_step1(&mut self, req: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if req.len() != 68 {
            return Err(CryptoError::InvalidLength {
                expected: 68,
                got: req.len(),
            });
        }

        let mut client_x_raw = [0u8; 32];
        client_x_raw.copy_from_slice(&req[4..36]);
        let mut client_ed_raw = [0u8; 32];
        client_ed_raw.copy_from_slice(&req[36..68]);

        // 1. Generate ephemeral X25519 keypair and compute ECDH shared secret
        let server_x_sec = X25519Secret::random_from_rng(OsRng);
        let server_x_pub = X25519PublicKey::from(&server_x_sec).to_bytes();
        let shared = server_x_sec
            .diffie_hellman(&X25519PublicKey::from(client_x_raw))
            .to_bytes();

        // 2. Sign (server_x_pub || client_x_pub) with receiver's Ed25519 identity key
        let mut sig_msg = [0u8; 64];
        sig_msg[..32].copy_from_slice(&server_x_pub);
        sig_msg[32..].copy_from_slice(&client_x_raw);
        let sig = self.identity.signing_key.sign(&sig_msg).to_bytes();

        // 3. Derive AES-128-CTR key & IV via SHA-512 KDF
        let aes_key = sha512_kdf_16(b"Pair-Verify-AES-Key", &shared);
        let aes_iv = sha512_kdf_16(b"Pair-Verify-AES-IV", &shared);

        // 4. Encrypt 64-byte signature using keystream bytes 0..64
        let mut enc_sig = sig;
        let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());
        cipher.apply_keystream(&mut enc_sig);

        self.client_x_pub = Some(client_x_raw);
        self.client_ed_pub = Some(client_ed_raw);
        self.server_x_pub = Some(server_x_pub);
        self.shared_secret = Some(shared);
        self.verify_aes_key = Some(aes_key);
        self.verify_aes_iv = Some(aes_iv);
        self.paired = false;

        let mut resp = Vec::with_capacity(96);
        resp.extend_from_slice(&server_x_pub);
        resp.extend_from_slice(&enc_sig);
        Ok(resp)
    }

    fn handle_pair_verify_step2(&mut self, req: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if req.len() != 68 {
            return Err(CryptoError::InvalidLength {
                expected: 68,
                got: req.len(),
            });
        }

        let (Some(client_x_pub), Some(server_x_pub), Some(client_ed_raw), Some(aes_key), Some(aes_iv)) = (
            self.client_x_pub,
            self.server_x_pub,
            self.client_ed_pub,
            self.verify_aes_key,
            self.verify_aes_iv,
        ) else {
            return Err(CryptoError::MissingPhase1State);
        };

        // Decrypt client's 64-byte signature using keystream bytes 64..128
        let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());
        let mut skip = [0u8; 64];
        cipher.apply_keystream(&mut skip);
        let mut client_sig = [0u8; 64];
        client_sig.copy_from_slice(&req[4..68]);
        cipher.apply_keystream(&mut client_sig);

        let mut verify_msg = [0u8; 64];
        verify_msg[..32].copy_from_slice(&client_x_pub);
        verify_msg[32..].copy_from_slice(&server_x_pub);

        let verifying_key =
            VerifyingKey::from_bytes(&client_ed_raw).map_err(|_| CryptoError::InvalidClientKey)?;
        let sig = Signature::from_bytes(&client_sig);
        verifying_key
            .verify(&verify_msg, &sig)
            .map_err(|_| CryptoError::SignatureVerificationFailed)?;

        self.paired = true;
        Ok(Vec::new())
    }
}

/// Continuous AES-128-CTR stream cipher for AirPlay Mirroring H.264 payloads.
/// Key & IV are derived via SHA-512 from the decrypted 16-byte `ekey` + `ecdh_secret`
/// and `streamConnectionID` per Apple AirPlay Mirroring specification.
pub struct MirrorVideoCipher {
    cipher: Aes128Ctr,
}

impl MirrorVideoCipher {
    pub fn new(aes_key_16: &[u8; 16], ecdh_shared_secret: &[u8; 32], stream_conn_id: u64) -> Self {
        // Step 1: eaes_key = SHA512(aes_key || ecdh_secret)[0..16]
        let mut h = Sha512::new();
        h.update(aes_key_16);
        h.update(ecdh_shared_secret);
        let eaes_hash = h.finalize();
        let eaes_key = &eaes_hash[..16];

        // Step 2: stream_key = SHA512("AirPlayStreamKey{id}" || eaes_key)[0..16]
        //         stream_iv  = SHA512("AirPlayStreamIV{id}"  || eaes_key)[0..16]
        let key_salt = format!("AirPlayStreamKey{stream_conn_id}");
        let iv_salt = format!("AirPlayStreamIV{stream_conn_id}");
        let stream_key = sha512_kdf_16(key_salt.as_bytes(), eaes_key);
        let stream_iv = sha512_kdf_16(iv_salt.as_bytes(), eaes_key);

        Self {
            cipher: Aes128Ctr::new(&stream_key.into(), &stream_iv.into()),
        }
    }

    pub fn from_raw_key_iv(stream_key: [u8; 16], stream_iv: [u8; 16]) -> Self {
        Self {
            cipher: Aes128Ctr::new(&stream_key.into(), &stream_iv.into()),
        }
    }

    pub fn decrypt_in_place(&mut self, payload: &mut [u8]) {
        self.cipher.apply_keystream(payload);
    }
}

/// Per-packet AES-128-CBC cipher for AirPlay RAOP audio packets (AAC-ELD / ALAC / LPCM).
///
/// Per Apple AirPlay RAOP specification (verified against `UxPlay` `raop_rtp.c`):
/// - Key is `SHA-512(aes_key_16 || ecdh_shared_secret)[0..16]` (same `eaes_key` as video).
/// - Each UDP RTP audio payload is decrypted independently starting from `eiv` (16 bytes).
/// - Trailing remainder bytes (`payload.len() % 16`) are left unencrypted by iOS.
#[derive(Clone)]
pub struct RaopAudioCipher {
    cipher: Aes128,
    iv: [u8; 16],
}

impl RaopAudioCipher {
    pub fn new(aes_key_16: &[u8; 16], ecdh_shared_secret: &[u8; 32], eiv: [u8; 16]) -> Self {
        let mut h = Sha512::new();
        h.update(aes_key_16);
        h.update(ecdh_shared_secret);
        let digest = h.finalize();
        let mut key = [0u8; 16];
        key.copy_from_slice(&digest[..16]);
        Self {
            cipher: Aes128::new(GenericArray::from_slice(&key)),
            iv: eiv,
        }
    }

    /// Decrypt one RTP audio payload in place (AES-128-CBC, trailing `< 16` bytes untouched).
    pub fn decrypt_packet_in_place(&self, payload: &mut [u8]) {
        let mut prev = self.iv;
        for chunk in payload.chunks_exact_mut(16) {
            let mut ct_saved = [0u8; 16];
            ct_saved.copy_from_slice(chunk);
            let block = GenericArray::from_mut_slice(chunk);
            self.cipher.decrypt_block(block);
            for i in 0..16 {
                chunk[i] ^= prev[i];
            }
            prev = ct_saved;
        }
    }

    /// Encrypt one RTP audio payload in place (used for end-to-end loopback tests).
    pub fn encrypt_packet_in_place(&self, payload: &mut [u8]) {
        let mut prev = self.iv;
        for chunk in payload.chunks_exact_mut(16) {
            for i in 0..16 {
                chunk[i] ^= prev[i];
            }
            let block = GenericArray::from_mut_slice(chunk);
            self.cipher.encrypt_block(block);
            prev.copy_from_slice(chunk);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FpSetupHeader {
    pub major_version: u8,
    pub minor_version: u8,
    pub phase: u8,
    pub mode: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FairPlayError {
    MalformedPayload(&'static str),
    BlockedProtectedAuthentication { header: FpSetupHeader },
}

/// Parses an inbound `POST /fp-setup` `FPLY` packet header without executing DRM bypasses.
pub fn parse_fp_setup_header(req: &[u8]) -> Result<FpSetupHeader, FairPlayError> {
    if req.len() < 12 || &req[..4] != b"FPLY" {
        return Err(FairPlayError::MalformedPayload("missing FPLY magic or < 12 bytes"));
    }
    let phase = if req.len() == 164 { 2 } else { req[6] };
    let mode = if req.len() >= 15 { Some(req[14]) } else { None };
    Ok(FpSetupHeader {
        major_version: req[4],
        minor_version: req[5],
        phase,
        mode,
    })
}

/// Clean architectural boundary for `POST /fp-setup` and `ekey` key-unwrapping.
/// Default implementation (`StrictCleanroomFairPlay`) parses packets deterministically and
/// fails closed with `BlockedProtectedAuthentication`.
pub trait FairPlayProvider: Send + Sync {
    fn handle_fp_setup(&mut self, req: &[u8]) -> Result<Vec<u8>, FairPlayError>;
    fn decrypt_ekey(&mut self, ekey_72: &[u8]) -> Result<[u8; 16], FairPlayError>;
}

#[derive(Default)]
pub struct StrictCleanroomFairPlay;

impl FairPlayProvider for StrictCleanroomFairPlay {
    fn handle_fp_setup(&mut self, req: &[u8]) -> Result<Vec<u8>, FairPlayError> {
        let header = parse_fp_setup_header(req)?;
        Err(FairPlayError::BlockedProtectedAuthentication { header })
    }

    fn decrypt_ekey(&mut self, _ekey_72: &[u8]) -> Result<[u8; 16], FairPlayError> {
        Err(FairPlayError::BlockedProtectedAuthentication {
            header: FpSetupHeader {
                major_version: 3,
                minor_version: 1,
                phase: 2,
                mode: None,
            },
        })
    }
}

fn sha512_kdf_16(salt: &[u8], secret: &[u8]) -> [u8; 16] {
    let mut hasher = Sha512::new();
    hasher.update(salt);
    hasher.update(secret);
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_iphone_pair_setup_and_pair_verify_succeeds_and_rejects_tampering() {
        let server_id = ServerIdentity::generate();
        let mut server = SessionCrypto::new(server_id.clone());

        // Simulated iPhone client keys
        let client_ed = ServerIdentity::generate();
        let client_x_sec = X25519Secret::random_from_rng(OsRng);
        let client_x_pub = X25519PublicKey::from(&client_x_sec).to_bytes();

        // 1. POST /pair-setup
        let server_ed_pk = server.handle_pair_setup(&client_ed.public_key_bytes()).unwrap();
        assert_eq!(server_ed_pk, server_id.public_key_bytes());

        // 2. POST /pair-verify Step 1 (client -> server)
        let mut step1_req = Vec::with_capacity(68);
        step1_req.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
        step1_req.extend_from_slice(&client_x_pub);
        step1_req.extend_from_slice(&client_ed.public_key_bytes());
        let step1_resp = server.handle_pair_verify(&step1_req).unwrap();
        assert_eq!(step1_resp.len(), 96);

        // Client verifies server's encrypted signature
        let mut server_x_pub = [0u8; 32];
        server_x_pub.copy_from_slice(&step1_resp[..32]);
        let shared = client_x_sec
            .diffie_hellman(&X25519PublicKey::from(server_x_pub))
            .to_bytes();
        let aes_key = sha512_kdf_16(b"Pair-Verify-AES-Key", &shared);
        let aes_iv = sha512_kdf_16(b"Pair-Verify-AES-IV", &shared);

        let mut cipher = Aes128Ctr::new(&aes_key.into(), &aes_iv.into());
        let mut dec_server_sig = [0u8; 64];
        dec_server_sig.copy_from_slice(&step1_resp[32..96]);
        cipher.apply_keystream(&mut dec_server_sig);

        let mut srv_msg = [0u8; 64];
        srv_msg[..32].copy_from_slice(&server_x_pub);
        srv_msg[32..].copy_from_slice(&client_x_pub);
        VerifyingKey::from_bytes(&server_ed_pk)
            .unwrap()
            .verify(&srv_msg, &Signature::from_bytes(&dec_server_sig))
            .expect("server Ed25519 signature must verify");

        // 3. POST /pair-verify Step 2 (client signs client_x || server_x at CTR offset 64..128)
        let mut cli_msg = [0u8; 64];
        cli_msg[..32].copy_from_slice(&client_x_pub);
        cli_msg[32..].copy_from_slice(&server_x_pub);
        let mut enc_cli_sig = client_ed.signing_key.sign(&cli_msg).to_bytes();
        cipher.apply_keystream(&mut enc_cli_sig);

        let mut step2_req = Vec::with_capacity(68);
        step2_req.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        step2_req.extend_from_slice(&enc_cli_sig);

        // Tampered signature must fail!
        let mut tampered = step2_req.clone();
        tampered[10] ^= 0xFF;
        assert_eq!(
            server.handle_pair_verify(&tampered),
            Err(CryptoError::SignatureVerificationFailed)
        );
        assert!(!server.is_paired());

        // Authentic signature passes!
        let step2_resp = server.handle_pair_verify(&step2_req).unwrap();
        assert!(step2_resp.is_empty());
        assert!(server.is_paired());
    }

    #[test]
    fn mirror_video_cipher_roundtrips_continuous_ctr_stream() {
        let k = [0xA5u8; 16];
        let s = [0x5Au8; 32];
        let mut enc = MirrorVideoCipher::new(&k, &s, 987654321);
        let mut dec = MirrorVideoCipher::new(&k, &s, 987654321);

        let mut p1 = b"first H.264 NALU chunk".to_vec();
        let mut p2 = b"second continuous chunk".to_vec();
        enc.decrypt_in_place(&mut p1);
        enc.decrypt_in_place(&mut p2);
        assert_ne!(&p1, b"first H.264 NALU chunk");

        dec.decrypt_in_place(&mut p1);
        dec.decrypt_in_place(&mut p2);
        assert_eq!(&p1, b"first H.264 NALU chunk");
        assert_eq!(&p2, b"second continuous chunk");
    }

    #[test]
    fn fp_setup_parses_fply_header_and_fails_closed() {
        let mut fp = StrictCleanroomFairPlay;
        let challenge = [
            b'F', b'P', b'L', b'Y', 0x03, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x04, 0x02, 0x00,
            0x02, 0x00,
        ];
        let err = fp.handle_fp_setup(&challenge).unwrap_err();
        assert_eq!(
            err,
            FairPlayError::BlockedProtectedAuthentication {
                header: FpSetupHeader {
                    major_version: 3,
                    minor_version: 1,
                    phase: 1,
                    mode: Some(2),
                }
            }
        );
    }
}
