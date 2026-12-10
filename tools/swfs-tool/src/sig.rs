// SPDX-License-Identifier: LGPL-3.0-or-later
//! AWS SigV4 signing for the S3 gateways, a line-by-line port of the `sign`
//! function in the old `tools/swfs-gate.py` (service s3, region us-east-1,
//! signed headers `host;x-amz-content-sha256;x-amz-date`).

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::secret::Secret;

pub const REGION: &str = "us-east-1";
pub const SERVICE: &str = "s3";
pub const SIGNED_HEADERS: &str = "host;x-amz-content-sha256;x-amz-date";

/// Lowercase hex of sha256, no extra dependency for one formatting loop.
pub fn hex_sha256(data: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(data) {
        out.push(hex_char(b >> 4));
        out.push(hex_char(b & 0x0f));
    }
    out
}

fn hex_char(n: u8) -> char {
    (b'0' + n + if n < 10 { 0 } else { b'a' - b'0' - 10 }) as char
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("hmac takes any key size");
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

/// Headers the S3 call needs.
pub struct SigHeaders {
    pub amz_date: String,
    pub payload_hash: String,
    pub authorization: String,
}

/// Pure signing core: identical math to `swfs-gate.py`, timestamp passed in
/// so tests can pin it to a known-good vector. The wide signature is
/// deliberate: every SigV4 input stays a separate, greppable argument.
#[allow(clippy::too_many_arguments)]
pub fn sign(
    access: &[u8],
    secret: &Secret,
    method: &str,
    host: &str,
    path: &str,
    body: &[u8],
    amz: &str,
    day: &str,
) -> SigHeaders {
    let payload_hash = hex_sha256(body);
    let canonical = format!(
        "{method}\n{path}\n\nhost:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz}\n\n{SIGNED_HEADERS}\n{payload_hash}"
    );
    let scope = format!("{day}/{REGION}/{SERVICE}/aws4_request");
    let mut key = [b"AWS4".to_vec(), secret.expose().to_vec()].concat();
    for part in [day, REGION, SERVICE, "aws4_request"] {
        key = hmac_sha256(&key, part.as_bytes());
    }
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}",
        hex_sha256(canonical.as_bytes())
    );
    let signature = hmac_sha256(&key, to_sign.as_bytes());
    let mut sig_hex = String::with_capacity(64);
    for b in signature {
        sig_hex.push(hex_char(b >> 4));
        sig_hex.push(hex_char(b & 0x0f));
    }
    // The access-key id is an identifier, not the secret; it travels in the
    // clear in every AWS request by design.
    let access_str = String::from_utf8_lossy(access);
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_str}/{scope}, SignedHeaders={SIGNED_HEADERS}, Signature={sig_hex}"
    );
    SigHeaders {
        amz_date: amz.to_owned(),
        payload_hash,
        authorization,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Vector from an independent SigV4 implementation (the Python signer this one replaced agrees with it) with a fixed
    // timestamp (20261027T120000Z), AKIDEXAMPLE /
    // wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY, PUT to
    // 192.0.2.10:8333/health/gate/123-box-0-box-1 with body "gate".
    #[test]
    fn matches_python_sign_vector() {
        let secret = Secret::new(b"wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_vec());
        let h = sign(
            b"AKIDEXAMPLE",
            &secret,
            "PUT",
            "192.0.2.10:8333",
            "/health/gate/123-box-0-box-1",
            b"gate",
            "20261027T120000Z",
            "20261027",
        );
        assert_eq!(
            h.payload_hash,
            "c974e17b8e7321ce8c12983de3d0ed4a289821f579bbe0925b0181a4bc8e8d80"
        );
        assert_eq!(
            h.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261027/us-east-1/s3/aws4_request, \
             SignedHeaders=host;x-amz-content-sha256;x-amz-date, \
             Signature=90a064b67896674d6fdac64ebd00496e55d3b33da2db6108cc227af1c12c67b1"
        );
    }

    #[test]
    fn empty_body_hash_matches_sha256_empty() {
        assert_eq!(
            hex_sha256(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
