//! RSA and ECDSA signatures for `crypto.createSign`.

use base64::prelude::{Engine as _, BASE64_STANDARD};
use ring::rand::SystemRandom;
use ring::signature::{self, EcdsaKeyPair, EcdsaSigningAlgorithm, RsaKeyPair};
use serde_json::{json, Value};

enum Key {
    Rsa(RsaKeyPair),
    Ec(&'static str, EcdsaKeyPair),
}

const CURVES: [(&str, &str, &EcdsaSigningAlgorithm); 2] = [
    (
        "prime256v1",
        "sha256",
        &signature::ECDSA_P256_SHA256_ASN1_SIGNING,
    ),
    (
        "secp384r1",
        "sha384",
        &signature::ECDSA_P384_SHA384_ASN1_SIGNING,
    ),
];

fn parse(pem: &[u8]) -> Result<Key, String> {
    let pem = std::str::from_utf8(pem).map_err(|_| "the key is not PEM text")?;
    let (_, rest) = pem
        .split_once("-----BEGIN ")
        .ok_or("the key is not in PEM format")?;
    let (label, rest) = rest.split_once("-----").ok_or("the PEM key is cut off")?;
    let (body, _) = rest
        .split_once("-----END ")
        .ok_or("the PEM key is cut off")?;
    let body: String = body.split_whitespace().collect();
    let der = BASE64_STANDARD
        .decode(body)
        .map_err(|e| format!("the PEM key is damaged: {e}"))?;
    match label {
        "RSA PRIVATE KEY" => RsaKeyPair::from_der(&der)
            .map(Key::Rsa)
            .map_err(|e| format!("cannot use this RSA key: {e}")),
        "PRIVATE KEY" => {
            let rng = SystemRandom::new();
            for (curve, _, algorithm) in CURVES {
                if let Ok(key) = EcdsaKeyPair::from_pkcs8(algorithm, &der, &rng) {
                    return Ok(Key::Ec(curve, key));
                }
            }
            RsaKeyPair::from_pkcs8(&der)
                .map(Key::Rsa)
                .map_err(|e| format!("cannot use this private key: {e}"))
        }
        "EC PRIVATE KEY" => Err(
            "EC keys must be in PKCS#8 format; convert with `openssl pkcs8 -topk8 -nocrypt`"
                .to_string(),
        ),
        other => Err(format!("cannot sign with a PEM `{other}`")),
    }
}

/// What Node reports as `asymmetricKeyType` and `asymmetricKeyDetails`.
pub fn key_info(pem: &[u8]) -> Result<Value, String> {
    Ok(match parse(pem)? {
        Key::Rsa(key) => json!({
            "type": "rsa",
            "details": { "modulusLength": key.public().modulus_len() * 8 },
        }),
        Key::Ec(curve, _) => json!({ "type": "ec", "details": { "namedCurve": curve } }),
    })
}

/// Sign `data`; ECDSA signatures are DER encoded, as Node's are.
pub fn sign(hash: &str, pem: &[u8], data: &[u8], pss: bool) -> Result<Vec<u8>, String> {
    let rng = SystemRandom::new();
    let failed = |_| "signing failed".to_string();
    match parse(pem)? {
        Key::Rsa(key) => {
            let padding: &dyn signature::RsaEncoding = match (hash, pss) {
                ("sha256", false) => &signature::RSA_PKCS1_SHA256,
                ("sha384", false) => &signature::RSA_PKCS1_SHA384,
                ("sha512", false) => &signature::RSA_PKCS1_SHA512,
                ("sha256", true) => &signature::RSA_PSS_SHA256,
                ("sha384", true) => &signature::RSA_PSS_SHA384,
                ("sha512", true) => &signature::RSA_PSS_SHA512,
                _ => return Err(format!("RSA signatures with {hash} are not supported")),
            };
            let mut out = vec![0; key.public().modulus_len()];
            key.sign(padding, &rng, data, &mut out).map_err(failed)?;
            Ok(out)
        }
        Key::Ec(curve, key) => {
            if !CURVES.iter().any(|(c, h, _)| *c == curve && *h == hash) {
                return Err(format!("{curve} keys cannot sign with {hash}"));
            }
            let signature = key.sign(&rng, data).map_err(failed)?;
            Ok(signature.as_ref().to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecdsa_signatures_verify() {
        let key = rcgen::KeyPair::generate().expect("P-256 key");
        let pem = key.serialize_pem();
        assert_eq!(
            key_info(pem.as_bytes()).expect("info")["details"]["namedCurve"],
            "prime256v1"
        );
        let signature = sign("sha256", pem.as_bytes(), b"data", false).expect("sign");
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, key.public_key_raw())
            .verify(b"data", &signature)
            .expect("verifies");
        assert!(sign("sha512", pem.as_bytes(), b"data", false).is_err());
        assert!(sign("sha256", b"secret", b"data", false).is_err());
    }
}
