use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

const SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01, 0x06, 0x08, 0x2A,
    0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
const ECDSA_WITH_SHA256: [u8; 8] = [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02];
const COMMON_NAME: [u8; 3] = [0x55, 0x04, 0x03];
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub type Fingerprint = [u8; 32];

pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn from_b64url(text: &str) -> Option<Vec<u8>> {
    let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
    (URL_SAFE_NO_PAD.encode(&bytes) == text).then_some(bytes)
}

pub fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub fn spki_der(point: &[u8; 65]) -> Vec<u8> {
    let mut d = SPKI_PREFIX.to_vec();
    d.extend_from_slice(point);
    d
}

pub fn fingerprint(point: &[u8; 65]) -> Fingerprint {
    let digest = ring::digest::digest(&ring::digest::SHA256, &spki_der(point));
    digest.as_ref().try_into().expect("SHA-256 is 32 bytes")
}

pub fn mac_id(fp: &[u8]) -> String {
    let mut out = String::with_capacity(16);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &b in fp.iter().take(10) {
        buffer = (buffer << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(CROCKFORD[((buffer >> bits) & 31) as usize] as char);
        }
        buffer &= (1 << bits) - 1;
    }
    out
}

type Tlv<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

fn tlv(d: &[u8]) -> Option<Tlv<'_>> {
    let tag = *d.first()?;
    let first = *d.get(1)?;
    let (len, head) = if first < 0x80 {
        (first as usize, 2)
    } else {
        let n = (first & 0x7F) as usize;
        if n == 0 || n > 3 {
            return None;
        }
        let mut v = 0usize;
        for &b in d.get(2..2 + n)? {
            v = (v << 8) | b as usize;
        }
        if v < 0x80 || (n > 1 && v >> ((n - 1) * 8) == 0) {
            return None;
        }
        (v, 2 + n)
    };
    let end = head.checked_add(len)?;
    Some((tag, d.get(head..end)?, d.get(..end)?, d.get(end..)?))
}

pub fn leaf_point(cert: &[u8]) -> Option<[u8; 65]> {
    let (0x30, body, _, rest) = tlv(cert)? else {
        return None;
    };
    if !rest.is_empty() {
        return None;
    }
    let (0x30, tbs, _, _) = tlv(body)? else {
        return None;
    };
    let mut cur = tbs;
    if *cur.first()? == 0xA0 {
        cur = tlv(cur)?.3;
    }
    for expected in [0x02u8, 0x30, 0x30, 0x30, 0x30] {
        let (tag, _, _, next) = tlv(cur)?;
        if tag != expected {
            return None;
        }
        cur = next;
    }
    let (0x30, _, whole, _) = tlv(cur)? else {
        return None;
    };
    if whole.len() != SPKI_PREFIX.len() + 65 || whole[..SPKI_PREFIX.len()] != SPKI_PREFIX {
        return None;
    }
    let point: [u8; 65] = whole[SPKI_PREFIX.len()..].try_into().ok()?;
    (point[0] == 0x04).then_some(point)
}

fn der_len(n: usize) -> Vec<u8> {
    if n < 0x80 {
        return vec![n as u8];
    }
    let bytes: Vec<u8> = n
        .to_be_bytes()
        .iter()
        .copied()
        .skip_while(|b| *b == 0)
        .collect();
    let mut out = vec![0x80 | bytes.len() as u8];
    out.extend(bytes);
    out
}

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend(der_len(content.len()));
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    der(0x30, &parts.concat())
}

pub struct Identity {
    pkcs8: Vec<u8>,
    key: EcdsaKeyPair,
    pub point: [u8; 65],
    pub fingerprint: Fingerprint,
    pub recognition_key: [u8; 32],
}

#[derive(Debug)]
pub struct IdentityError(pub &'static str);

impl Identity {
    pub fn generate() -> Result<Identity, IdentityError> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|_| IdentityError("no P-256 key could be made"))?;
        let mut recognition = [0u8; 32];
        rng.fill(&mut recognition)
            .map_err(|_| IdentityError("the random source failed"))?;
        Identity::from_parts(pkcs8.as_ref().to_vec(), recognition)
    }

    pub fn from_parts(
        pkcs8: Vec<u8>,
        recognition_key: [u8; 32],
    ) -> Result<Identity, IdentityError> {
        let rng = SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8, &rng)
            .map_err(|_| IdentityError("the stored key is not a P-256 key"))?;
        let point: [u8; 65] = key
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| IdentityError("unexpected public key size"))?;
        Ok(Identity {
            fingerprint: fingerprint(&point),
            pkcs8,
            key,
            point,
            recognition_key,
        })
    }

    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    pub fn mac_id(&self) -> String {
        mac_id(&self.fingerprint)
    }

    pub fn sign(&self, data: &[u8]) -> Result<Vec<u8>, IdentityError> {
        let rng = SystemRandom::new();
        self.key
            .sign(&rng, data)
            .map(|s| s.as_ref().to_vec())
            .map_err(|_| IdentityError("the key could not sign"))
    }

    pub fn certificate(&self) -> Result<Vec<u8>, IdentityError> {
        let rng = SystemRandom::new();
        let (mut cn, mut serial) = ([0u8; 8], [0u8; 16]);
        rng.fill(&mut cn)
            .map_err(|_| IdentityError("the random source failed"))?;
        rng.fill(&mut serial)
            .map_err(|_| IdentityError("the random source failed"))?;
        serial[0] = (serial[0] & 0x7F) | 0x01;
        let hex: String = cn.iter().map(|b| format!("{b:02x}")).collect();
        let atv = seq(&[&der(0x06, &COMMON_NAME), &der(0x0C, hex.as_bytes())]);
        let name = seq(&[&der(0x31, &atv)]);
        let algorithm = seq(&[&der(0x06, &ECDSA_WITH_SHA256)]);
        let validity = seq(&[&der(0x17, b"260101000000Z"), &der(0x18, b"99991231235959Z")]);
        let version = der(0xA0, &der(0x02, &[2]));
        let tbs = seq(&[
            &version,
            &der(0x02, &serial),
            &algorithm,
            &name,
            &validity,
            &name,
            &spki_der(&self.point),
        ]);
        let sig = self.sign(&tbs)?;
        let mut bits = vec![0u8];
        bits.extend(sig);
        Ok(seq(&[&tbs, &algorithm, &der(0x03, &bits)]))
    }
}
