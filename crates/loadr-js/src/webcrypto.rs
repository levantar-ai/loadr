//! What `webcrypto.js` does not do in JavaScript: ciphers, elliptic curves and RSA.

use aes::cipher::{Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::aes::cipher::consts::{U12, U16};
use aes_gcm::AesGcm;
use num_bigint::BigUint;
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::signature::KeyPair as _;
use ring::{pbkdf2, signature};
use rsa::pkcs8::{DecodePrivateKey as _, DecodePublicKey as _, EncodePrivateKey as _};
use rsa::{Pkcs1v15Sign, PrivateKey, Pss, PublicKey};
use sha2::Digest as _;
use x25519_dalek::StaticSecret;

/// Do `operation` of the curve, hash or mode `name`; what `number` and `parts` are
/// depends on it. Yes and no are `[1]` and `[0]`.
pub fn run(
    operation: &str,
    name: &str,
    number: usize,
    parts: &[Vec<u8>],
) -> Result<Vec<u8>, String> {
    let part = |i: usize| parts.get(i).map(Vec::as_slice).unwrap_or_default();
    match operation {
        "encrypt" => aes(name, true, number, part(0), part(1), part(2), part(3)),
        "decrypt" => aes(name, false, number, part(0), part(1), part(2), part(3)),
        "ec" => match name {
            "P-256" => p256_curve::run(number, parts),
            "P-384" => p384_curve::run(number, parts),
            "P-521" => p521_curve::run(number, parts),
            "Ed25519" | "X25519" => edwards(name == "Ed25519", number, parts),
            _ => Err(format!("the curve {name} is not supported")),
        },
        "rsa-verify" => rsa_verify(name, number == 1, part(0), part(1), part(2), part(3)),
        // PKCS #8, of a new key with the public exponent in the first part.
        "rsa-generate" => {
            // The search for a key with an even one would never end.
            if part(0).last().is_none_or(|last| last % 2 == 0) {
                return Err("the public exponent must be odd".to_string());
            }
            let exponent = rsa::BoxedUint::from_be_slice_vartime(part(0));
            let key = rsa::PrivateKey::new_with_exp(&mut rand::rng(), number, exponent);
            let key = key.map_err(|e| format!("cannot generate this RSA key: {e}"))?;
            let der = key.to_pkcs8_der().map_err(|e| e.to_string())?;
            Ok(der.as_bytes().to_vec())
        }
        // What `ring` does not do: other sizes of keys and salts, and SHA-1. `number` is
        // 0 for PKCS #1 v1.5, or one more than the length of the PSS salt.
        "rsa-sign" | "rsa-check" => {
            macro_rules! with {
                ($hash:ty) => {{
                    let hashed = <$hash>::digest(part(1));
                    let pss = number.checked_sub(1).map(Pss::<$hash>::new_with_salt);
                    let plain = Pkcs1v15Sign::new::<$hash>();
                    if operation == "rsa-check" {
                        let key = PublicKey::from_public_key_der(part(0));
                        let key = key.map_err(|e| e.to_string())?;
                        let valid = match pss {
                            Some(pss) => key.verify(pss, &hashed, part(2)),
                            None => key.verify(plain, &hashed, part(2)),
                        };
                        return Ok(vec![valid.is_ok().into()]);
                    }
                    let key = PrivateKey::from_pkcs8_der(part(0));
                    let key = key.map_err(|e| e.to_string())?;
                    let rng = &mut rand::rng();
                    match pss {
                        Some(pss) => key.sign_with_rng(rng, pss, &hashed),
                        None => key.sign_with_rng(rng, plain, &hashed),
                    }
                }};
            }
            let signature = match name {
                "sha1" => with!(sha1::Sha1),
                "sha256" => with!(sha2::Sha256),
                "sha384" => with!(sha2::Sha384),
                "sha512" => with!(sha2::Sha512),
                _ => return Err(format!("RSA signatures with {name} are not supported")),
            };
            signature.map_err(|e| e.to_string())
        }
        // base ^ exponent mod modulus
        "rsa-power" => {
            let [base, exponent, modulus] = [0, 1, 2].map(|i| BigUint::from_bytes_be(part(i)));
            if modulus == BigUint::ZERO || base >= modulus {
                return Err("the data is too large for this RSA key".to_string());
            }
            let result = base.modpow(&exponent, &modulus).to_bytes_be();
            let mut out = vec![0; (modulus.bits() as usize).div_ceil(8) - result.len()];
            out.extend(result);
            Ok(out)
        }
        "pbkdf2" => {
            let algorithm = match name {
                "sha1" => pbkdf2::PBKDF2_HMAC_SHA1,
                "sha256" => pbkdf2::PBKDF2_HMAC_SHA256,
                "sha384" => pbkdf2::PBKDF2_HMAC_SHA384,
                "sha512" => pbkdf2::PBKDF2_HMAC_SHA512,
                _ => return Err(format!("PBKDF2 with {name} is not supported")),
            };
            let rounds = u32::try_from(number)
                .ok()
                .and_then(std::num::NonZeroU32::new);
            let rounds = rounds.ok_or("PBKDF2 needs at least one iteration")?;
            // The third part only says how long the result is.
            let mut out = part(2).to_vec();
            pbkdf2::derive(algorithm, rounds, part(1), part(0), &mut out);
            Ok(out)
        }
        _ => Err(format!("unknown operation {operation}")),
    }
}

trait BlockCipher {
    fn encrypt(&self, block: &mut [u8; 16]);
    fn decrypt(&self, block: &mut [u8; 16]);
}

impl<C: BlockCipherEncrypt<BlockSize = U16> + BlockCipherDecrypt<BlockSize = U16>> BlockCipher
    for C
{
    fn encrypt(&self, block: &mut [u8; 16]) {
        let block: &mut Block<C> = block.into();
        self.encrypt_block(block);
    }
    fn decrypt(&self, block: &mut [u8; 16]) {
        let block: &mut Block<C> = block.into();
        self.decrypt_block(block);
    }
}

fn aes(
    mode: &str,
    encrypt: bool,
    counter_bits: usize,
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, String> {
    if mode == "gcm" {
        return gcm(encrypt, key, iv, data, aad);
    }
    let bad_key = |_| "AES keys have 128, 192 or 256 bits".to_string();
    let cipher: Box<dyn BlockCipher> = match key.len() {
        16 => Box::new(Aes128::new_from_slice(key).map_err(bad_key)?),
        24 => Box::new(Aes192::new_from_slice(key).map_err(bad_key)?),
        _ => Box::new(Aes256::new_from_slice(key).map_err(bad_key)?),
    };
    let mut state: [u8; 16] = iv.try_into().map_err(|_| "the IV must have 16 bytes")?;
    let mut out = Vec::with_capacity(data.len() + 16);
    match (mode, encrypt) {
        ("cbc", true) => {
            let mut data = data.to_vec();
            let padding = 16 - data.len() % 16;
            data.extend(std::iter::repeat_n(padding as u8, padding));
            for block in data.as_chunks::<16>().0 {
                state.iter_mut().zip(block).for_each(|(s, b)| *s ^= b);
                cipher.encrypt(&mut state);
                out.extend(state);
            }
        }
        ("cbc", false) => {
            let failed = || "decryption failed".to_string();
            if data.is_empty() || !data.len().is_multiple_of(16) {
                return Err(failed());
            }
            for chunk in data.as_chunks::<16>().0 {
                let mut block = *chunk;
                cipher.decrypt(&mut block);
                out.extend(block.iter().zip(state).map(|(b, s)| b ^ s));
                state.copy_from_slice(chunk);
            }
            let padding = usize::from(*out.last().ok_or_else(failed)?);
            let (rest, padded) = out.split_at(out.len().saturating_sub(padding));
            if !(1..=16).contains(&padding) || padded.iter().any(|b| usize::from(*b) != padding) {
                return Err(failed());
            }
            out.truncate(rest.len());
        }
        ("ctr", _) => {
            if !(1..=128).contains(&counter_bits) {
                return Err("the counter has 1 to 128 bits".to_string());
            }
            // The counter is the last bits of the block; the others stay.
            let mask = u128::MAX >> (128 - counter_bits);
            let blocks = data.len().div_ceil(16) as u128;
            if counter_bits < 64 && blocks > mask + 1 {
                return Err("the data is too long for this counter".to_string());
            }
            let start = u128::from_be_bytes(state);
            for (i, chunk) in data.chunks(16).enumerate() {
                let counter = start.wrapping_add(i as u128) & mask;
                let mut block = ((start & !mask) | counter).to_be_bytes();
                cipher.encrypt(&mut block);
                out.extend(chunk.iter().zip(block).map(|(d, b)| d ^ b));
            }
        }
        _ => return Err(format!("AES-{mode} is not supported")),
    }
    Ok(out)
}

fn gcm(encrypt: bool, key: &[u8], iv: &[u8], msg: &[u8], aad: &[u8]) -> Result<Vec<u8>, String> {
    macro_rules! with {
        ($aes:ty, $size:ty) => {{
            let cipher = AesGcm::<$aes, $size>::new_from_slice(key).map_err(|e| e.to_string())?;
            let nonce = iv.try_into().map_err(|_| "wrong IV length")?;
            let payload = Payload { msg, aad };
            match encrypt {
                true => cipher.encrypt(nonce, payload),
                false => cipher.decrypt(nonce, payload),
            }
        }};
    }
    let done = match (key.len(), iv.len()) {
        (16, 12) => with!(Aes128, U12),
        (24, 12) => with!(Aes192, U12),
        (32, 12) => with!(Aes256, U12),
        (16, 16) => with!(Aes128, U16),
        (24, 16) => with!(Aes192, U16),
        (32, 16) => with!(Aes256, U16),
        (16 | 24 | 32, n) => return Err(format!("AES-GCM takes an IV of 12 or 16 bytes, not {n}")),
        _ => return Err("AES keys have 128, 192 or 256 bits".to_string()),
    };
    done.map_err(|_| "the data does not match its authentication tag".to_string())
}

/// Operations of one curve. Private keys are the bare number, public keys the
/// uncompressed point, signatures r and s.
macro_rules! curve {
    ($module:ident, $curve:ident, $size:literal, $first:literal) => {
        mod $module {
            use super::*;
            use $curve::ecdsa::signature::hazmat::{PrehashSigner as _, PrehashVerifier as _};
            use $curve::ecdsa::{Signature, SigningKey, VerifyingKey};
            use $curve::elliptic_curve::sec1::ToSec1Point as _;
            use $curve::{PublicKey, SecretKey};

            fn secret(bytes: &[u8]) -> Result<SecretKey, String> {
                SecretKey::from_slice(bytes).map_err(|_| "not a private key of this curve".into())
            }

            fn public(bytes: &[u8]) -> Result<PublicKey, String> {
                PublicKey::from_sec1_bytes(bytes)
                    .map_err(|_| "not a public key of this curve".into())
            }

            pub fn run(operation: usize, parts: &[Vec<u8>]) -> Result<Vec<u8>, String> {
                let part = |i: usize| parts.get(i).map(Vec::as_slice).unwrap_or_default();
                match operation {
                    // A new private key.
                    0 => loop {
                        let mut bytes = [0; $size];
                        let random = SystemRandom::new().fill(&mut bytes);
                        random.map_err(|_| "no random numbers")?;
                        bytes[0] &= $first;
                        if let Ok(key) = SecretKey::from_slice(&bytes) {
                            return Ok(key.to_bytes().to_vec());
                        }
                    },
                    // Its public key.
                    1 => {
                        let point = secret(part(0))?.public_key().to_sec1_point(false);
                        Ok(point.as_bytes().to_vec())
                    }
                    // Uncompressed, and checked.
                    2 => Ok(public(part(0))?.to_sec1_point(false).as_bytes().to_vec()),
                    3 => {
                        let key = SigningKey::from(secret(part(0))?);
                        let signature: Signature =
                            key.sign_prehash(part(1)).map_err(|_| "signing failed")?;
                        Ok(signature.to_bytes().to_vec())
                    }
                    4 => {
                        let key = VerifyingKey::from(public(part(0))?);
                        let valid = Signature::from_slice(part(2))
                            .is_ok_and(|s| key.verify_prehash(part(1), &s).is_ok());
                        Ok(vec![valid.into()])
                    }
                    // What both sides of a key exchange know.
                    _ => {
                        let shared = secret(part(0))?.diffie_hellman(&public(part(1))?);
                        Ok(shared.raw_secret_bytes().to_vec())
                    }
                }
            }
        }
    };
}
curve!(p256_curve, p256, 32, 0xff);
curve!(p384_curve, p384, 48, 0xff);
curve!(p521_curve, p521, 66, 0x01);

/// The same operations for Ed25519 (which signs messages, not hashes) and X25519.
fn edwards(signs: bool, operation: usize, parts: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let part = |i: usize| parts.get(i).map(Vec::as_slice).unwrap_or_default();
    let key = |i: usize| {
        <[u8; 32]>::try_from(part(i)).map_err(|_| "keys of this curve have 32 bytes".to_string())
    };
    let pair =
        || signature::Ed25519KeyPair::from_seed_unchecked(&key(0)?).map_err(|e| e.to_string());
    Ok(match (operation, signs) {
        (0, _) => {
            let mut bytes = [0; 32];
            let random = SystemRandom::new().fill(&mut bytes);
            random.map_err(|_| "no random numbers")?;
            bytes.to_vec()
        }
        (1, true) => pair()?.public_key().as_ref().to_vec(),
        (1, false) => x25519_dalek::PublicKey::from(&StaticSecret::from(key(0)?))
            .as_bytes()
            .to_vec(),
        (2, _) => key(0)?.to_vec(),
        (3, true) => pair()?.sign(part(1)).as_ref().to_vec(),
        (4, true) => {
            let key = signature::UnparsedPublicKey::new(&signature::ED25519, part(0));
            vec![key.verify(part(1), part(2)).is_ok().into()]
        }
        (5, false) => {
            let shared = StaticSecret::from(key(0)?).diffie_hellman(&key(1)?.into());
            if !shared.was_contributory() {
                return Err("the other side's key is not a usable one".to_string());
            }
            shared.as_bytes().to_vec()
        }
        _ => return Err("this curve cannot do that".to_string()),
    })
}

fn rsa_verify(
    hash: &str,
    pss: bool,
    n: &[u8],
    e: &[u8],
    data: &[u8],
    signature: &[u8],
) -> Result<Vec<u8>, String> {
    let algorithm = match (hash, pss) {
        ("sha1", false) => &signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY,
        ("sha256", false) => &signature::RSA_PKCS1_2048_8192_SHA256,
        ("sha384", false) => &signature::RSA_PKCS1_2048_8192_SHA384,
        ("sha512", false) => &signature::RSA_PKCS1_2048_8192_SHA512,
        ("sha256", true) => &signature::RSA_PSS_2048_8192_SHA256,
        ("sha384", true) => &signature::RSA_PSS_2048_8192_SHA384,
        ("sha512", true) => &signature::RSA_PSS_2048_8192_SHA512,
        _ => return Err(format!("RSA signatures with {hash} are not supported")),
    };
    let key = signature::RsaPublicKeyComponents { n, e };
    Ok(vec![key.verify(algorithm, data, signature).is_ok().into()])
}

#[cfg(test)]
mod tests {
    use rsa::traits::PublicKeyParts as _;

    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let digits = text.as_bytes().chunks(2);
        let byte = |pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap_or(""), 16);
        digits.map(|pair| byte(pair).expect("hex")).collect()
    }

    /// Published test vectors.
    #[test]
    fn ciphers_match_the_standard() {
        // NIST SP 800-38A, F.2.1 (first block) and F.5.1.
        let key = hex("2b7e151628aed2a6abf7158809cf4f3c");
        let text = hex("6bc1bee22e409f96e93d7e117393172a");
        let iv = hex("000102030405060708090a0b0c0d0e0f");
        let parts = [key.clone(), iv, text.clone()];
        let sealed = run("encrypt", "cbc", 0, &parts).expect("cbc");
        assert_eq!(sealed[..16], hex("7649abac8119b246cee98e9b12e9197d"));
        let parts = [key.clone(), parts[1].clone(), sealed];
        assert_eq!(run("decrypt", "cbc", 0, &parts).expect("cbc"), text);
        let mut damaged = parts.clone();
        damaged[2][31] ^= 1;
        assert!(run("decrypt", "cbc", 0, &damaged).is_err());

        let counter = hex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff");
        let two = [text.clone(), hex("ae2d8a571e03ac9c9eb76fac45af8e51")].concat();
        let sealed = run("encrypt", "ctr", 64, &[key, counter, two]).expect("ctr");
        let expected = "874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff";
        assert_eq!(sealed, hex(expected));

        // The GCM specification, test case 2.
        let zero = vec![0; 16];
        let parts = [zero.clone(), vec![0; 12], zero.clone(), vec![]];
        let sealed = run("encrypt", "gcm", 0, &parts).expect("gcm");
        let expected = "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf";
        assert_eq!(sealed, hex(expected));
        let parts = [zero.clone(), vec![0; 12], sealed, vec![1]];
        assert!(run("decrypt", "gcm", 0, &parts).is_err());
    }

    #[test]
    fn edwards_curves_match_the_standards() {
        // RFC 8032, section 7.1, test 2.
        let seed = hex("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb");
        let public = hex("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c");
        let signature = hex(concat!(
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da",
            "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
        ));
        let ed = |operation, parts: &[Vec<u8>]| run("ec", "Ed25519", operation, parts);
        assert_eq!(ed(1, std::slice::from_ref(&seed)), Ok(public.clone()));
        assert_eq!(ed(3, &[seed, vec![0x72]]), Ok(signature.clone()));
        let check = |message| ed(4, &[public.clone(), vec![message], signature.clone()]);
        assert_eq!((check(0x72), check(0x73)), (Ok(vec![1]), Ok(vec![0])));

        // RFC 7748, section 6.1.
        let ann = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let bob = hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
        let shared = hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        let x = |operation, parts: &[Vec<u8>]| run("ec", "X25519", operation, parts);
        assert_eq!(x(5, &[ann.clone(), bob]), Ok(shared));
        assert!(x(5, &[ann, vec![0; 32]]).is_err());
    }

    /// The two implementations agree with each other.
    #[test]
    fn rsa_keys_of_any_kind() {
        let generate = |bits, exponent: &[u8]| run("rsa-generate", "", bits, &[exponent.to_vec()]);
        assert!(generate(2048, &[2]).is_err() && generate(2048, &[]).is_err());
        let private = generate(2048, &[1, 0, 1]).expect("key");
        let key = PrivateKey::from_pkcs8_der(&private).expect("PKCS #8");
        let public = key.to_public_key();
        let spki = rsa::pkcs8::EncodePublicKey::to_public_key_der(&public).expect("SPKI");
        let (n, e) = (public.n_bytes().to_vec(), public.e_bytes().to_vec());
        let data = b"hello".to_vec();
        for (hash, salt) in [
            ("sha256", 0),
            ("sha256", 33),
            ("sha512", 65),
            ("sha1", 1),
            ("sha1", 0),
        ] {
            let parts = [private.clone(), data.clone()];
            let signature = run("rsa-sign", hash, salt, &parts).expect(hash);
            let check = |data: &[u8]| {
                let parts = [spki.as_bytes().to_vec(), data.to_vec(), signature.clone()];
                run("rsa-check", hash, salt, &parts)
            };
            assert_eq!(check(&data), Ok(vec![1]), "{hash} {salt}");
            assert_eq!(check(b"other"), Ok(vec![0]), "{hash} {salt}");
            if hash != "sha1" {
                let parts = [n.clone(), e.clone(), data.clone(), signature];
                let usual = run("rsa-verify", hash, usize::from(salt > 0), &parts);
                assert_eq!(usual, Ok(vec![1]), "{hash} {salt}");
            }
        }
    }

    #[test]
    fn curves_sign_and_agree() {
        for curve in ["P-256", "P-384", "P-521"] {
            let ec = |operation, parts: &[Vec<u8>]| run("ec", curve, operation, parts);
            let (a, b) = (ec(0, &[]).expect("key"), ec(0, &[]).expect("key"));
            let public = |key: &Vec<u8>| ec(1, std::slice::from_ref(key)).expect("public");
            // SHA-1 is much shorter than any of the curves.
            let hash = vec![7; 20];
            let signature = ec(3, &[a.clone(), hash.clone()]).expect("sign");
            let check = |hash: Vec<u8>| ec(4, &[public(&a), hash, signature.clone()]);
            assert_eq!(check(hash), Ok(vec![1]), "{curve}");
            assert_eq!(check(vec![8; 20]), Ok(vec![0]), "{curve}");
            let ours = ec(5, &[a.clone(), public(&b)]).expect("agree");
            assert_eq!(ec(5, &[b.clone(), public(&a)]), Ok(ours), "{curve}");
            assert!(ec(2, &[vec![4; 65]]).is_err());
        }
    }
}
