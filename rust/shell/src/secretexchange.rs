//! The keyring "sx-aes-1" secret exchange (gcr's `GcrSecretExchange`),
//! byte-compatible with gnome-keyring/gcr: Diffie-Hellman over the 1536-bit
//! IKE MODP group (RFC 3526 group 5, generator 2), HKDF-SHA256 truncated to
//! a 16-byte transport key, AES-128-CBC with PKCS#7 padding under a random
//! IV, and a GLib key-file wire form. Port of `secretexchange.go`.

use std::io::Read;

use aes::cipher::block_padding::NoPadding;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use cbc::{Decryptor, Encryptor};
use hkdf::Hkdf;
use num_bigint::BigUint;
use sha2::Sha256;

pub const SX_PROTOCOL: &str = "sx-aes-1";
pub const SX_PRIME_LEN: usize = 192;

const SX_PRIME_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1",
    "29024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245",
    "E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3D",
    "C2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F",
    "83655D23DCA3AD961C62F356208552BB9ED529077096966D",
    "670C354E4ABC9804F1746C08CA237327FFFFFFFFFFFFFFFF",
);

fn sx_prime() -> BigUint {
    BigUint::parse_bytes(SX_PRIME_HEX.as_bytes(), 16).expect("group prime hex parses")
}

fn sx_gen() -> BigUint {
    BigUint::from(2u32)
}

fn random_bytes(len: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; len];
    let mut file =
        std::fs::File::open("/dev/urandom").map_err(|err| format!("open /dev/urandom: {err}"))?;
    file.read_exact(&mut buf)
        .map_err(|err| format!("read /dev/urandom: {err}"))?;
    Ok(buf)
}

/// One side of the exchange. `begin` ships our public key, `receive` derives
/// the transport key from the peer's public key (and decrypts a secret when
/// one rides along), `send` seals a secret under the derived key.
#[derive(Default)]
pub struct SecretExchange {
    privkey: Option<BigUint>,
    pubkey: Option<BigUint>,
    key: Option<[u8; 16]>,
    derived: bool,
}

impl SecretExchange {
    pub fn new() -> SecretExchange {
        SecretExchange::default()
    }

    fn generate(&mut self) -> Result<(), String> {
        if self.privkey.is_some() {
            return Ok(());
        }
        let prime = sx_prime();
        // Uniform-ish exponent in [1, p-2]: random bytes reduced mod p-2.
        let modulus = &prime - BigUint::from(2u32);
        let drawn = BigUint::from_bytes_be(&random_bytes(SX_PRIME_LEN)?);
        let privkey = (&drawn % &modulus) + BigUint::from(1u32);
        self.pubkey = Some(sx_gen().modpow(&privkey, &prime));
        self.privkey = Some(privkey);
        Ok(())
    }

    /// Starts the exchange: our public key, no secret. Mirrors
    /// `gcr_secret_exchange_begin`.
    pub fn begin(&mut self) -> Result<String, String> {
        self.generate()?;
        let pubkey = self.pubkey.clone().expect("generate sets public key");
        Ok(encode_key_file(&[("public", &b64(&pubkey.to_bytes_be()))]))
    }

    /// Parses a peer wire string: derives the transport key on first call,
    /// decrypts a secret when present (`Ok(None)` when the peer sent only
    /// its public key, mirroring Go's nil secret).
    pub fn receive(&mut self, wire: &str) -> Result<Option<Vec<u8>>, String> {
        let fields = parse_key_file(wire);
        self.generate()?;
        if !self.derived {
            let peer_b64 = match fields.get("public") {
                Some(value) if !value.is_empty() => value.clone(),
                _ => return Err("secret exchange: missing public key".to_string()),
            };
            let peer_bytes = b64_decode(&peer_b64)?;
            let peer = BigUint::from_bytes_be(&peer_bytes);
            let shared = peer.modpow(self.privkey.as_ref().expect("generated"), &sx_prime());
            // Left-zero-padded to the prime length, like gcr.
            let shared_bytes = shared.to_bytes_be();
            let mut ikm = vec![0u8; SX_PRIME_LEN];
            let offset = SX_PRIME_LEN.saturating_sub(shared_bytes.len());
            ikm[offset..]
                .copy_from_slice(&shared_bytes[shared_bytes.len().saturating_sub(SX_PRIME_LEN)..]);
            self.key = Some(
                hkdf_sha256(&ikm, None, &[], 16)
                    .try_into()
                    .expect("16 bytes"),
            );
            self.derived = true;
        }
        let Some(secret_b64) = fields.get("secret") else {
            return Ok(None);
        };
        let iv_b64 = fields.get("iv").cloned().unwrap_or_default();
        let iv = b64_decode(&iv_b64)?;
        let ciphertext = b64_decode(secret_b64)?;
        let key = self.key.expect("derived above");
        Ok(Some(decrypt(&key, &ciphertext, &iv)?))
    }

    /// Builds a wire string with our public key and, for `Some(secret)`, the
    /// sealed secret and IV. `receive` must have run first.
    pub fn send(&self, secret: Option<&[u8]>) -> Result<String, String> {
        if !self.derived {
            return Err("secret exchange: key not yet derived".to_string());
        }
        let key = self.key.expect("derived flag implies key");
        let pubkey_b64 = b64(&self.pubkey.clone().expect("generated").to_bytes_be());
        let mut entries: Vec<(&str, String)> = vec![("public", pubkey_b64)];
        if let Some(secret) = secret {
            let (ciphertext, iv) = encrypt(&key, secret)?;
            entries.push(("secret", b64(&ciphertext)));
            entries.push(("iv", b64(&iv)));
        }
        let refs: Vec<(&str, &str)> = entries.iter().map(|(k, v)| (*k, v.as_str())).collect();
        Ok(encode_key_file(&refs))
    }
}

type Aes128CbcEnc = Encryptor<aes::Aes128>;
type Aes128CbcDec = Decryptor<aes::Aes128>;

fn encrypt(key: &[u8; 16], plain: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let iv_vec = random_bytes(16)?;
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&iv_vec);
    let padded = pkcs7_pad(plain, 16);
    let mut ciphertext = vec![0u8; padded.len()];
    Aes128CbcEnc::new(key.into(), &iv.into())
        .encrypt_padded_b2b_mut::<NoPadding>(&padded, &mut ciphertext)
        .map_err(|err| err.to_string())?;
    Ok((ciphertext, iv_vec))
}

fn decrypt(key: &[u8; 16], ciphertext: &[u8], iv: &[u8]) -> Result<Vec<u8>, String> {
    if iv.len() != 16 {
        return Err("secret exchange: bad iv length".to_string());
    }
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err("secret exchange: bad ciphertext length".to_string());
    }
    let mut iv_arr = [0u8; 16];
    iv_arr.copy_from_slice(iv);
    let mut plain = vec![0u8; ciphertext.len()];
    Aes128CbcDec::new(key.into(), &iv_arr.into())
        .decrypt_padded_b2b_mut::<NoPadding>(ciphertext, &mut plain)
        .map_err(|err| err.to_string())?;
    pkcs7_unpad(&plain, 16)
}

/// RFC 5869 HKDF-SHA256. A `None` salt defaults to HashLen zero bytes (the
/// hkdf crate's empty-salt behaviour) and empty info contributes nothing,
/// matching egg_hkdf_perform.
pub fn hkdf_sha256(ikm: &[u8], salt: Option<&[u8]>, info: &[u8], length: usize) -> Vec<u8> {
    let hkdf = Hkdf::<Sha256>::new(salt, ikm);
    let mut out = vec![0u8; length];
    hkdf.expand(info, &mut out)
        .expect("output length within HKDF-SHA256 limits");
    out
}

pub fn pkcs7_pad(data: &[u8], block: usize) -> Vec<u8> {
    let pad_len = block - data.len() % block;
    let mut out = data.to_vec();
    out.resize(out.len() + pad_len, pad_len as u8);
    out
}

pub fn pkcs7_unpad(data: &[u8], block: usize) -> Result<Vec<u8>, String> {
    let bad = || "secret exchange: bad padding".to_string();
    if data.is_empty() || !data.len().is_multiple_of(block) {
        return Err(bad());
    }
    let pad = data[data.len() - 1] as usize;
    if pad == 0 || pad > block || pad > data.len() {
        return Err(bad());
    }
    if data[data.len() - pad..]
        .iter()
        .any(|byte| *byte as usize != pad)
    {
        return Err(bad());
    }
    Ok(data[..data.len() - pad].to_vec())
}

pub fn encode_key_file(entries: &[(&str, &str)]) -> String {
    let mut out = format!("[{SX_PROTOCOL}]\n");
    for (key, value) in entries {
        out.push_str(key);
        out.push('=');
        out.push_str(value);
        out.push('\n');
    }
    out
}

/// Reads `key=value` lines out of a gcr exchange string. Group headers and
/// comments are ignored, as in Go.
pub fn parse_key_file(wire: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for line in wire.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('[') || line.starts_with('#') {
            continue;
        }
        if let Some(eq) = line.find('=') {
            if eq > 0 {
                out.insert(
                    line[..eq].trim().to_string(),
                    line[eq + 1..].trim().to_string(),
                );
            }
        }
    }
    out
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(B64_ALPHABET[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Standard-alphabet decoding with Go `base64.StdEncoding` error wording.
pub fn b64_decode(text: &str) -> Result<Vec<u8>, String> {
    let corrupt = |index: usize| format!("illegal base64 data at input byte {index}");
    let bytes = text.as_bytes();
    let mut table = [255u8; 256];
    for (index, byte) in B64_ALPHABET.iter().enumerate() {
        table[*byte as usize] = index as u8;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut i = 0;
    while i < bytes.len() {
        // One 4-char quantum; '=' padding only terminates the input.
        let mut vals = [0u32; 4];
        let mut pads = 0usize;
        for slot in 0..4 {
            if i + slot >= bytes.len() {
                return Err(corrupt(bytes.len()));
            }
            let byte = bytes[i + slot];
            if byte == b'=' {
                pads += 1;
                vals[slot] = 0;
            } else if pads > 0 || table[byte as usize] == 255 {
                return Err(corrupt(i + slot));
            } else {
                vals[slot] = table[byte as usize] as u32;
            }
        }
        let triple = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push((triple >> 16) as u8);
        if pads < 2 {
            out.push((triple >> 8) as u8);
        }
        if pads < 1 {
            out.push(triple as u8);
        }
        i += 4;
        if pads > 0 && i < bytes.len() {
            return Err(corrupt(i));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
            .collect()
    }

    // Guard the group prime: gcr uses the 1536-bit MODP group, so a
    // transcription slip silently breaks interop.
    #[test]
    fn secret_exchange_prime() {
        let prime = sx_prime();
        assert_eq!(prime.bits(), 1536, "prime bit length");
        assert_eq!(prime.to_bytes_be().len(), SX_PRIME_LEN, "prime byte length");
    }

    // Drive both halves the way gcr does: prompter begins, client receives
    // and replies with its public, prompter receives and seals the secret,
    // client decrypts. Both sides derive the same key and recover the bytes.
    #[test]
    fn secret_exchange_round_trip() {
        let secrets: Vec<Vec<u8>> = vec![
            b"hunter2".to_vec(),
            b"".to_vec(),
            b"a".to_vec(),
            vec![b'x'; 16],
            "pâsswörd with spaces 🔐".as_bytes().to_vec(),
        ];
        for secret in secrets {
            let mut prompter = SecretExchange::new();
            let begin = prompter.begin().expect("begin");

            let mut client = SecretExchange::new();
            assert_eq!(client.receive(&begin).expect("client receive"), None);
            let client_pub = client.send(None).expect("client send");

            assert_eq!(
                prompter.receive(&client_pub).expect("prompter receive"),
                None
            );
            assert_eq!(
                prompter.key, client.key,
                "derived keys differ between peers"
            );

            let sealed = prompter.send(Some(&secret)).expect("prompter send");
            let got = client
                .receive(&sealed)
                .expect("client decrypt")
                .expect("secret present");
            assert_eq!(got, secret);
        }
    }

    // HKDF against RFC 5869 test case 1 (same vector as the hkdf crate docs).
    #[test]
    fn hkdf_vector() {
        let ikm = vec![0x0bu8; 22];
        let salt = unhex("000102030405060708090a0b0c");
        let info = unhex("f0f1f2f3f4f5f6f7f8f9");
        let want = unhex(concat!(
            "3cb25f25faacd57a90434f64d0362f2a",
            "2d2d0a90cf1a5a4c5db02d56ecc4c5bf",
            "34007208d5b887185865"
        ));
        assert_eq!(hkdf_sha256(&ikm, Some(&salt), &info, 42), want);
    }

    #[test]
    fn pkcs7() {
        let cases: Vec<Vec<u8>> = vec![Vec::new(), b"a".to_vec(), vec![b'z'; 15], vec![b'z'; 16]];
        for input in cases {
            let padded = pkcs7_pad(&input, 16);
            assert_eq!(padded.len() % 16, 0);
            assert!(!padded.is_empty());
            assert!(padded.len() > input.len());
            assert_eq!(pkcs7_unpad(&padded, 16).expect("unpad"), input);
        }
        assert!(
            pkcs7_unpad(&[1, 2, 3], 16).is_err(),
            "non-block-aligned input must fail"
        );
        assert!(
            pkcs7_unpad(&[0u8; 16], 16).is_err(),
            "zero pad byte must fail"
        );
        let mut bad = pkcs7_pad(b"hello", 16);
        let last = bad.len() - 1;
        bad[last] = 9;
        assert!(
            pkcs7_unpad(&bad, 16).is_err(),
            "inconsistent pad bytes must fail"
        );
    }

    #[test]
    fn key_file_round_trip() {
        let wire = encode_key_file(&[("public", "QUJD"), ("secret", "REVG"), ("iv", "R0hJ")]);
        assert!(wire.starts_with("[sx-aes-1]\npublic=QUJD\n"));
        let fields = parse_key_file(&wire);
        assert_eq!(fields.get("public").map(String::as_str), Some("QUJD"));
        assert_eq!(fields.get("secret").map(String::as_str), Some("REVG"));
        // Comments, headers, and blank lines are ignored; spaces trimmed.
        let messy = "# comment\n\n[sx-aes-1]\n public = QUJD \nbareline\n=novalue\n";
        let fields = parse_key_file(messy);
        assert_eq!(fields.get("public").map(String::as_str), Some("QUJD"));
        assert_eq!(fields.len(), 1);
    }

    #[test]
    fn send_before_derive_fails() {
        let exchange = SecretExchange::new();
        assert_eq!(
            exchange.send(Some(b"x")).expect_err("must fail"),
            "secret exchange: key not yet derived"
        );
    }

    #[test]
    fn receive_missing_public_fails() {
        let mut exchange = SecretExchange::new();
        assert_eq!(
            exchange.receive("[sx-aes-1]\n").expect_err("must fail"),
            "secret exchange: missing public key"
        );
    }

    #[test]
    fn base64_round_trip_and_errors() {
        for case in [
            &b""[..],
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0u8, 255, 128][..],
        ] {
            assert_eq!(b64_decode(&b64(case)).expect("decode"), case);
        }
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        assert!(b64_decode("!!!").is_err());
        assert!(
            b64_decode("Zg").is_err(),
            "missing padding must fail like Go StdEncoding"
        );
        assert!(
            b64_decode("Zg==Zg==").is_err(),
            "data after padding must fail"
        );
    }

    #[test]
    fn decrypt_rejects_bad_iv_and_ciphertext() {
        let key = [7u8; 16];
        assert_eq!(
            decrypt(&key, &[0u8; 16], &[0u8; 8]).expect_err("bad iv"),
            "secret exchange: bad iv length"
        );
        assert_eq!(
            decrypt(&key, &[0u8; 7], &[0u8; 16]).expect_err("bad ct"),
            "secret exchange: bad ciphertext length"
        );
        assert_eq!(
            decrypt(&key, &[], &[0u8; 16]).expect_err("empty ct"),
            "secret exchange: bad ciphertext length"
        );
    }

    // Port of gcr_interop_test.go: the reference client built from /tmp/gcrx.c
    // (GCRX_BIN) must decrypt what this side seals, byte-for-byte. Skips
    // without the compiled reference, exactly like Go.
    #[test]
    fn secret_exchange_vs_gcr() {
        let Ok(bin) = std::env::var("GCRX_BIN") else {
            eprintln!("set GCRX_BIN to the compiled gcr reference to run");
            return;
        };
        let dir = std::env::temp_dir().join(format!("redku-gcr-interop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let begin_in = dir.join("begin");
        let pub_out = dir.join("pub");
        let sealed_in = dir.join("sealed");
        let secret_out = dir.join("secret");

        let mut exchange = SecretExchange::new();
        let begin = exchange.begin().expect("begin");
        std::fs::write(&begin_in, &begin).expect("write begin");

        let mut cmd = std::process::Command::new(&bin)
            .args([&begin_in, &pub_out, &sealed_in, &secret_out])
            .spawn()
            .expect("spawn gcr reference");

        let mut peer_pub = Vec::new();
        for _ in 0..200 {
            if let Ok(data) = std::fs::read(&pub_out) {
                if !data.is_empty() {
                    peer_pub = data;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if peer_pub.is_empty() {
            let _ = cmd.kill();
            panic!("gcr produced no public key");
        }
        exchange
            .receive(std::str::from_utf8(&peer_pub).expect("utf8 public"))
            .expect("receive gcr public");

        let want = "GO-SECRET-🔐-xyz";
        let sealed = exchange.send(Some(want.as_bytes())).expect("send");
        std::fs::write(&sealed_in, &sealed).expect("write sealed");
        let status = cmd.wait().expect("gcr reference finishes");
        assert!(status.success(), "gcr reference failed: {status}");
        let got = std::fs::read(&secret_out).expect("read secret");
        assert_eq!(got, want.as_bytes());
    }
}
