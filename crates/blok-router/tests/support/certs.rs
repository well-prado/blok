//! Test certificates made in the test: Ed25519 keys from `ring`, X.509 v3 encoded by hand in DER
//! (no certificate generator is in the workspace's lock file).

use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};

const OID_ED25519: &[u8] = &[0x2b, 0x65, 0x70];
const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
const OID_SAN: &[u8] = &[0x55, 0x1d, 0x11];
const OID_EKU: &[u8] = &[0x55, 0x1d, 0x25];
const OID_BASIC: &[u8] = &[0x55, 0x1d, 0x13];
const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
const OID_CLIENT_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02];

/// What a test certificate says.
pub struct Spec<'a> {
    pub cn: &'a str,
    pub dns: &'a [&'a str],
    /// `(notBefore, notAfter)` as `YYYYMMDDHHMMSSZ`.
    pub validity: (&'a str, &'a str),
    pub server_auth: bool,
    pub ca: bool,
}

impl<'a> Spec<'a> {
    /// A leaf for `dns`, valid from 2020 to 2099, for server authentication.
    pub fn leaf(cn: &'a str, dns: &'a [&'a str]) -> Self {
        Self {
            cn,
            dns,
            validity: ("20200101000000Z", "20991231235959Z"),
            server_auth: true,
            ca: false,
        }
    }
}

/// An Ed25519 key pair with its PKCS#8 bytes.
pub struct Key {
    pkcs8: Vec<u8>,
    pair: Ed25519KeyPair,
}

impl Key {
    pub fn generate() -> Result<Self, ring::error::Unspecified> {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())?;
        let pair =
            Ed25519KeyPair::from_pkcs8(doc.as_ref()).map_err(|_| ring::error::Unspecified)?;
        Ok(Self {
            pkcs8: doc.as_ref().to_vec(),
            pair,
        })
    }

    pub fn pem(&self) -> Vec<u8> {
        pem("PRIVATE KEY", &self.pkcs8).into_bytes()
    }
}

/// A certificate: its DER and PEM.
pub struct Cert {
    pub der: Vec<u8>,
}

impl Cert {
    pub fn pem(&self) -> Vec<u8> {
        pem("CERTIFICATE", &self.der).into_bytes()
    }
}

/// A self-signed certificate for `spec` on `key`.
pub fn self_signed(spec: &Spec<'_>, key: &Key) -> Cert {
    signed(spec, key, spec.cn, key)
}

/// A certificate for `spec` on `key`, issued by `issuer_cn` and signed with `issuer_key`.
pub fn signed(spec: &Spec<'_>, key: &Key, issuer_cn: &str, issuer_key: &Key) -> Cert {
    let alg = seq(&[&tlv(0x06, OID_ED25519)]);
    let mut spki_bits = vec![0];
    spki_bits.extend_from_slice(key.pair.public_key().as_ref());
    let spki = seq(&[&alg, &tlv(0x03, &spki_bits)]);
    let tbs = seq(&[
        &tlv(0xa0, &tlv(0x02, &[2])),
        &tlv(0x02, &serial(spec.cn)),
        &alg,
        &name(issuer_cn),
        &seq(&[&time(spec.validity.0), &time(spec.validity.1)]),
        &name(spec.cn),
        &spki,
        &tlv(0xa3, &tlv(0x30, &extensions(spec).concat())),
    ]);
    let mut sig_bits = vec![0];
    sig_bits.extend_from_slice(issuer_key.pair.sign(&tbs).as_ref());
    Cert {
        der: seq(&[&tbs, &alg, &tlv(0x03, &sig_bits)]),
    }
}

fn extensions(spec: &Spec<'_>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    if !spec.dns.is_empty() {
        let names: Vec<Vec<u8>> = spec.dns.iter().map(|d| tlv(0x82, d.as_bytes())).collect();
        let refs: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
        out.push(extension(OID_SAN, false, &seq(&refs)));
    }
    if spec.ca {
        out.push(extension(OID_BASIC, true, &seq(&[&tlv(0x01, &[0xff])])));
    } else {
        let purpose = if spec.server_auth {
            OID_SERVER_AUTH
        } else {
            OID_CLIENT_AUTH
        };
        out.push(extension(OID_EKU, false, &seq(&[&tlv(0x06, purpose)])));
    }
    out
}

fn extension(oid: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    let oid = tlv(0x06, oid);
    let value = tlv(0x04, value);
    if critical {
        seq(&[&oid, &tlv(0x01, &[0xff]), &value])
    } else {
        seq(&[&oid, &value])
    }
}

fn name(cn: &str) -> Vec<u8> {
    let atv = seq(&[&tlv(0x06, OID_CN), &tlv(0x0c, cn.as_bytes())]);
    seq(&[&tlv(0x31, &atv)])
}

/// `UTCTime` before 2050, `GeneralizedTime` from it (RFC 5280 4.1.2.5).
fn time(generalized: &str) -> Vec<u8> {
    match generalized.get(..4).and_then(|y| y.parse::<u32>().ok()) {
        Some(year) if year < 2050 => tlv(0x17, generalized.get(2..).unwrap_or_default().as_bytes()),
        _ => tlv(0x18, generalized.as_bytes()),
    }
}

/// A positive serial derived from the name, so two certificates differ.
fn serial(cn: &str) -> Vec<u8> {
    let mut out = vec![0x01];
    out.extend(cn.bytes().take(16));
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = value.len();
    if len < 0x80 {
        out.push(u8::try_from(len).unwrap_or(0));
    } else {
        let bytes: Vec<u8> = len
            .to_be_bytes()
            .into_iter()
            .skip_while(|b| *b == 0)
            .collect();
        out.push(0x80 | u8::try_from(bytes.len()).unwrap_or(0));
        out.extend(bytes);
    }
    out.extend_from_slice(value);
    out
}

fn pem(label: &str, der: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::new();
    for chunk in der.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                b64.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                b64.push('=');
            }
        }
    }
    let lines: Vec<&str> = b64
        .as_bytes()
        .chunks(64)
        .filter_map(|c| std::str::from_utf8(c).ok())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}
