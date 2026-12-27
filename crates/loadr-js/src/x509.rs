//! What a certificate says, for scripts that check one.

use serde_json::{json, Value};
use sha1::Digest as _;
use x509_parser::prelude::*;
use x509_parser::public_key::PublicKey;

/// The first certificate in `pem` as JSON; large numbers are hexadecimal.
pub fn parse(pem: &[u8]) -> Result<Value, String> {
    let (_, block) = parse_x509_pem(pem).map_err(|_| "this is not a PEM certificate")?;
    let malformed = |e: &dyn std::fmt::Display| format!("malformed certificate: {e}");
    let (_, cert) = X509Certificate::from_der(&block.contents).map_err(|e| malformed(&e))?;
    let time = |time: ASN1Time| {
        let (date, zone) = (time.to_datetime(), 'Z');
        let (hour, minute, second) = date.to_hms();
        let (year, month, day) = (date.year(), u8::from(date.month()), date.day());
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{zone}")
    };
    let mut names = [const { Vec::new() }; 4];
    if let Ok(Some(others)) = cert.subject_alternative_name() {
        for name in &others.value.general_names {
            let (kind, name) = match name {
                GeneralName::DNSName(name) => (0, name.to_string()),
                GeneralName::RFC822Name(name) => (1, name.to_string()),
                GeneralName::IPAddress(ip) => (2, address(ip).ok_or("malformed IP address")?),
                GeneralName::URI(uri) => (3, uri.to_string()),
                _ => continue,
            };
            names[kind].push(name);
        }
    }
    Ok(json!({
        "subject": person(cert.subject()),
        "issuer": person(cert.issuer()),
        "notBefore": time(cert.validity().not_before),
        "notAfter": time(cert.validity().not_after),
        "altNames": names.concat(),
        "signatureAlgorithm": algorithm(&cert.signature_algorithm),
        "fingerPrint": sha1::Sha1::digest(&block.contents).to_vec(),
        "publicKey": public_key(cert.public_key()),
    }))
}

fn address(ip: &[u8]) -> Option<String> {
    let ip = match ip.len() {
        4 => std::net::IpAddr::from(<[u8; 4]>::try_from(ip).ok()?),
        _ => std::net::IpAddr::from(<[u8; 16]>::try_from(ip).ok()?),
    };
    Some(ip.to_string())
}

fn person(name: &X509Name) -> Value {
    let parts = name.iter_attributes().map(|part| {
        let value = part.as_str().map(str::to_string);
        // Old encodings, such as BMPString.
        let value = value.unwrap_or_else(|_| String::from_utf8_lossy(part.as_slice()).into());
        (part.attr_type().to_id_string(), value)
    });
    let parts: Vec<(String, String)> = parts.collect();
    let all = |id: &str| {
        let with = parts.iter().filter(|(kind, _)| kind == id);
        with.map(|(_, value)| value.as_str()).collect::<Vec<_>>()
    };
    let one = |id| all(id).last().copied().unwrap_or_default();
    let names = parts
        .iter()
        .map(|(id, value)| json!({ "type": id, "value": value }));
    json!({
        "commonName": one("2.5.4.3"),
        "country": one("2.5.4.6"),
        "postalCode": one("2.5.4.17"),
        "stateOrProvinceName": one("2.5.4.8"),
        "localityName": one("2.5.4.7"),
        "streetAddress": one("2.5.4.9"),
        "organizationName": one("2.5.4.10"),
        "organizationalUnitName": all("2.5.4.11"),
        "names": names.collect::<Vec<_>>(),
    })
}

fn algorithm(used: &AlgorithmIdentifier) -> String {
    let id = used.algorithm.to_id_string();
    let known = match id.as_str() {
        "1.2.840.113549.1.1.4" => "MD5-RSA",
        "1.2.840.113549.1.1.5" => "SHA1-RSA",
        "1.2.840.113549.1.1.11" => "SHA256-RSA",
        "1.2.840.113549.1.1.12" => "SHA384-RSA",
        "1.2.840.113549.1.1.13" => "SHA512-RSA",
        "1.2.840.113549.1.1.10" => "RSA-PSS",
        "1.2.840.10045.4.1" => "ECDSA-SHA1",
        "1.2.840.10045.4.3.2" => "ECDSA-SHA256",
        "1.2.840.10045.4.3.3" => "ECDSA-SHA384",
        "1.2.840.10045.4.3.4" => "ECDSA-SHA512",
        "1.3.101.112" => "Ed25519",
        _ => return id,
    };
    known.to_string()
}

fn public_key(key: &SubjectPublicKeyInfo) -> Value {
    let hex = |bytes: &[u8]| {
        let digits: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("0x{digits}")
    };
    match key.parsed() {
        Ok(PublicKey::RSA(rsa)) => {
            let e = rsa.try_exponent().unwrap_or_default();
            json!({ "algorithm": "RSA", "key": { "n": hex(rsa.modulus), "e": e } })
        }
        // An uncompressed point: 4, x and y.
        Ok(PublicKey::EC(point)) if point.data().first() == Some(&4) => {
            let (x, y) = point.data()[1..].split_at(point.data().len() / 2);
            let curve = key.algorithm.parameters.as_ref();
            let curve = curve.and_then(|curve| curve.as_oid().ok());
            let curve = curve.map(|curve| match curve.to_id_string().as_str() {
                "1.2.840.10045.3.1.7" => "P-256".to_string(),
                "1.3.132.0.34" => "P-384".to_string(),
                "1.3.132.0.35" => "P-521".to_string(),
                other => other.to_string(),
            });
            let key = json!({ "curve": curve, "x": hex(x), "y": hex(y) });
            json!({ "algorithm": "ECDSA", "key": key })
        }
        _ => {
            let bytes = json!(key.subject_public_key.data);
            json!({ "algorithm": algorithm(&key.algorithm), "key": { "bytes": bytes } })
        }
    }
}
