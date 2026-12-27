//! Private keys that are encrypted with a password.

use base64::Engine as _;
use cbc::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use legacy_md5::{Digest, Md5};
use rustls::pki_types::PrivateKeyDer;

/// Decrypt the key in `pem`: PKCS#8, or the older format of OpenSSL.
pub(crate) fn decrypt(pem: &str, password: &str) -> Result<PrivateKeyDer<'static>, String> {
    let begin = pem.lines().position(|line| {
        line.starts_with("-----BEGIN ") && line.trim_end().ends_with("PRIVATE KEY-----")
    });
    let lines = pem
        .lines()
        .skip(begin.ok_or("there is no private key")? + 1);
    let lines: Vec<_> = lines
        .take_while(|line| !line.starts_with("-----"))
        .collect();
    // Headers have a colon, which base64 does not.
    let (headers, body): (Vec<_>, Vec<_>) = lines.into_iter().partition(|line| line.contains(':'));
    let body: String = body.iter().map(|line| line.trim()).collect();
    let body = base64::engine::general_purpose::STANDARD.decode(body);
    let body = body.map_err(|e| e.to_string())?;
    let wrong = || "wrong password, or a damaged key".to_string();

    let Some(info) = headers
        .iter()
        .find_map(|line| line.strip_prefix("DEK-Info:"))
    else {
        let key = pkcs8::EncryptedPrivateKeyInfo::try_from(body.as_slice());
        let key = key.map_err(|e| e.to_string())?.decrypt(password);
        let key = key.map_err(|_| wrong())?.as_bytes().to_vec();
        return PrivateKeyDer::try_from(key).map_err(str::to_string);
    };

    let (cipher, iv) = info
        .trim()
        .split_once(',')
        .ok_or("DEK-Info is incomplete")?;
    let iv = (0..iv.len() / 2).map(|i| u8::from_str_radix(iv.get(i * 2..i * 2 + 2)?, 16).ok());
    let iv = iv
        .collect::<Option<Vec<u8>>>()
        .ok_or("DEK-Info is damaged")?;
    // OpenSSL's way to stretch a password: hashes of hashes, with the IV as salt.
    let key = |length: usize| {
        let (mut key, mut last) = (Vec::new(), Vec::new());
        while key.len() < length {
            let salt = iv.get(..8).unwrap_or_default();
            let hash = Md5::new().chain_update(&last).chain_update(password);
            last = hash.chain_update(salt).finalize().to_vec();
            key.extend_from_slice(&last);
        }
        key.truncate(length);
        key
    };
    macro_rules! open {
        ($cipher:ty, $length:literal) => {{
            let cipher = cbc::Decryptor::<$cipher>::new_from_slices(&key($length), &iv);
            let cipher = cipher.map_err(|_| "DEK-Info is damaged")?;
            let mut body = body.clone();
            let key = cipher.decrypt_padded_mut::<Pkcs7>(&mut body);
            key.map(<[u8]>::to_vec).map_err(|_| wrong())
        }};
    }
    let key = match cipher {
        "AES-128-CBC" => open!(legacy_aes::Aes128, 16),
        "AES-192-CBC" => open!(legacy_aes::Aes192, 24),
        "AES-256-CBC" => open!(legacy_aes::Aes256, 32),
        "DES-EDE3-CBC" => open!(des::TdesEde3, 24),
        "DES-CBC" => open!(des::Des, 8),
        other => Err(format!("the cipher {other} is not supported")),
    }?;
    PrivateKeyDer::try_from(key).map_err(|_| wrong())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One throwaway key, encrypted by OpenSSL in several ways.
    #[test]
    fn keys_from_openssl() {
        let new = [
            include_str!("../tests/keys/p8.pem"),
            include_str!("../tests/keys/scrypt.pem"),
        ];
        let old = [
            include_str!("../tests/keys/aes128.pem"),
            include_str!("../tests/keys/aes256.pem"),
            include_str!("../tests/keys/des3.pem"),
        ];
        for keys in [&new[..], &old[..]] {
            let first = decrypt(keys[0], "secret").expect("decrypt");
            rustls::crypto::ring::sign::any_supported_type(&first).expect("usable");
            for key in keys {
                assert_eq!(decrypt(key, "secret").as_ref(), Ok(&first));
                assert!(decrypt(key, "wrong").is_err());
            }
        }
        assert!(decrypt("nothing", "secret").is_err());
    }
}
