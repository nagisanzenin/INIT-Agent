//! RS256 (RSASSA-PKCS1-v1_5 with SHA-256, RFC 8017 §8.2) over one fixed public test key, std only, for the
//! `--oauth` mock's ID tokens, its JWKS and the Google service-account assertions it verifies (PV-18).
//!
//! The key is RFC 7515 Appendix A.2's published example key: never a secret, trusted by nothing but the
//! tests that ask the mock for it. The big-integer arithmetic is the minimum RSA needs: 64-bit limbs,
//! Montgomery multiplication (odd moduli only) and square-and-multiply exponentiation.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The JWK `kid` of the test key.
pub const TEST_KID: &str = "mock-rs256-1";

/// RFC 7515 A.2 `n` (base64url, split for line length).
const N_B64: &[&str] = &[
    "ofgWCuLjybRlzo0tZWJjNiuSfb4p4fAkd_wWJcyQoTbji9k0l8W26mPddxHmfHQp-Vaw-4qPCJrcS2mJPMEzP1Pt0Bm4d4Ql",
    "L-yRT-SFd2lZS-pCgNMsD1W_YpRPEwOWvG6b32690r2jZ47soMZo9wGzjb_7OMg0LOL-bSf63kpaSHSXndS5z5rexMdbBYUs",
    "LA9e-KXBdQOS-UTo7WTBEMa2R2CapHg665xsmtdVMTBQY4uDZlxvb3qCo5ZwKh9kG4LT6_I5IhlJH7aGhyxXFvUK-DWNmoud",
    "F8NAco9_h9iaGNj8q2ethFkMLs91kzk2PAcDTW9gb54h4FRWyuXpoQ",
];
/// RFC 7515 A.2 `d` (base64url).
const D_B64: &[&str] = &[
    "Eq5xpGnNCivDflJsRQBXHx1hdR1k6Ulwe2JZD50LpXyWPEAeP88vLNO97IjlA7_GQ5sLKMgvfTeXZx9SE-7YwVol2NXOoAJe",
    "46sui395IW_GO-pWJ1O0BkTGoVEn2bKVRUCgu-GjBVaYLU6f3l9kJfFNS3E0QbVdxzubSu3Mkqzjkn439X0M_V51gfpRLI9J",
    "YanrC4D4qAdGcopV_0ZHHzQlBjudU2QvXt4ehNYTCBr6XCLQUShb1juUO1ZdiYoFaFQT5Tw8bGUl_x_jTj3ccPDVZFD9pIuh",
    "LhBOneufuBiB4cS98l2SR_RQyGWSeWjnczT0QU91p1DhOVRuOopznQ",
];
#[cfg(test)]
/// RFC 7515 A.2's published signature (base64url).
const A2_SIG_B64: &[&str] = &[
    "cC4hiUPoj9Eetdgtv3hF80EGrhuB__dzERat0XF9g2VtQgr9PJbu3XOiZj5RZmh7AAuHIm4Bh-0Qc_lF5YKt_O8W2Fp5jujG",
    "bds9uJdbF9CUAr7t1dnZcAcQjbKBYNX4BAynRFdiuB--f_nZLgrnbyTyWzO75vRK5h6xBArLIARNPvkSjtQBMHlb1L07Qe7K",
    "0GarZRmB_eSN9383LcOLn6_dO--xi12jzDwusC-eOkHWEsqtFZESc6BfI7noOPqvhJ1phCnvWh6IeYI2w9QOYEUipUTI8np6",
    "LbgGY9Fs98rqVt5AXLIhWkWywlVmtVrBp0igcN_IoypGlUPQGe77Rw",
];
#[cfg(test)]
const A2_SIGNING_INPUT: &str = "eyJhbGciOiJSUzI1NiJ9.eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ";

/// SHA-256's DigestInfo prefix (RFC 8017 §9.2 note 1).
const SHA256_PREFIX: [u8; 19] = [
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05,
    0x00, 0x04, 0x20,
];

// ---------------------------------------------------------------- base64url (RFC 4648 §5, no padding)

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn b64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..=c.len() {
            out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// Decode base64url without padding (a trailing `=` run is tolerated); None on any other character or on
/// an impossible length.
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    if s.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in s.bytes() {
        let v = B64.iter().position(|&x| x == b)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (acc == 0).then_some(out)
}

fn key_part(parts: &[&str]) -> Vec<u8> {
    b64url_decode(&parts.concat()).unwrap_or_default()
}

/// The test key's modulus, big-endian.
pub fn test_n() -> Vec<u8> {
    key_part(N_B64)
}

/// The test key's public exponent (65537), big-endian.
pub fn test_e() -> Vec<u8> {
    vec![1, 0, 1]
}

/// The test key as a JWK (RFC 7517), as the mock's JWKS serves it.
pub fn test_jwk() -> Value {
    json!({"alg": "RS256", "e": b64url(&test_e()), "kid": TEST_KID, "kty": "RSA", "n": b64url(&test_n()), "use": "sig"})
}

// ---------------------------------------------------------------- big integers

/// Little-endian 64-bit limbs, exactly `k` of them.
fn from_be(b: &[u8], k: usize) -> Vec<u64> {
    let mut out = vec![0u64; k];
    for (i, byte) in b.iter().rev().enumerate() {
        if i / 8 < k {
            out[i / 8] |= u64::from(*byte) << (8 * (i % 8));
        }
    }
    out
}

fn to_be(x: &[u64], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for i in 0..len {
        let limb = x.get(i / 8).copied().unwrap_or(0);
        out[len - 1 - i] = (limb >> (8 * (i % 8))) as u8;
    }
    out
}

/// a >= b (same length).
fn ge(a: &[u64], b: &[u64]) -> bool {
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

/// a -= b (same length, a >= b).
fn sub_in(a: &mut [u64], b: &[u64]) {
    let mut borrow = 0u64;
    for i in 0..a.len() {
        let (d1, o1) = a[i].overflowing_sub(b[i]);
        let (d2, o2) = d1.overflowing_sub(borrow);
        a[i] = d2;
        borrow = u64::from(o1 || o2);
    }
}

struct Mont {
    n: Vec<u64>,
    /// -n⁻¹ mod 2⁶⁴.
    n0: u64,
    /// R² mod n, R = 2^(64k).
    rr: Vec<u64>,
}

impl Mont {
    fn new(n: Vec<u64>) -> Mont {
        let mut inv = 1u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(n[0].wrapping_mul(inv)));
        }
        let k = n.len();
        // R² mod n by doubling 1 (2·64·k times), keeping the value below n.
        let mut x = vec![0u64; k];
        x[0] = 1;
        for _ in 0..(2 * 64 * k) {
            let carry = x[k - 1] >> 63;
            for i in (1..k).rev() {
                x[i] = (x[i] << 1) | (x[i - 1] >> 63);
            }
            x[0] <<= 1;
            if carry == 1 || ge(&x, &n) {
                sub_in(&mut x, &n);
            }
        }
        Mont {
            n0: inv.wrapping_neg(),
            n,
            rr: x,
        }
    }

    /// a·b·R⁻¹ mod n (CIOS).
    fn mul(&self, a: &[u64], b: &[u64]) -> Vec<u64> {
        let k = self.n.len();
        let mut t = vec![0u64; k + 2];
        for &ai in a.iter().take(k) {
            let mut c = 0u128;
            for j in 0..k {
                let s = u128::from(t[j]) + u128::from(ai) * u128::from(b[j]) + c;
                t[j] = s as u64;
                c = s >> 64;
            }
            let s = u128::from(t[k]) + c;
            t[k] = s as u64;
            t[k + 1] = (s >> 64) as u64;
            let m = t[0].wrapping_mul(self.n0);
            let s = u128::from(t[0]) + u128::from(m) * u128::from(self.n[0]);
            let mut c = s >> 64;
            for j in 1..k {
                let s = u128::from(t[j]) + u128::from(m) * u128::from(self.n[j]) + c;
                t[j - 1] = s as u64;
                c = s >> 64;
            }
            let s = u128::from(t[k]) + c;
            t[k - 1] = s as u64;
            t[k] = t[k + 1] + (s >> 64) as u64;
            t[k + 1] = 0;
        }
        let mut r = t[..k].to_vec();
        if t[k] != 0 || ge(&r, &self.n) {
            sub_in(&mut r, &self.n);
        }
        r
    }

    /// base^exp mod n (base < n).
    fn pow(&self, base: &[u64], exp: &[u8]) -> Vec<u64> {
        let k = self.n.len();
        let mut one = vec![0u64; k];
        one[0] = 1;
        let b = self.mul(base, &self.rr);
        let mut acc = self.mul(&one, &self.rr);
        for byte in exp {
            for bit in (0..8).rev() {
                acc = self.mul(&acc, &acc);
                if byte >> bit & 1 == 1 {
                    acc = self.mul(&acc, &b);
                }
            }
        }
        self.mul(&acc, &one)
    }
}

/// x^exp mod n, all big-endian; None for an even or empty modulus or x ≥ n.
fn modpow(x: &[u8], exp: &[u8], n: &[u8]) -> Option<Vec<u8>> {
    let n = n
        .iter()
        .skip_while(|&&b| b == 0)
        .copied()
        .collect::<Vec<u8>>();
    if n.last().is_none_or(|b| b & 1 == 0) {
        return None;
    }
    let x: Vec<u8> = x.iter().skip_while(|&&b| b == 0).copied().collect();
    if x.len() > n.len() {
        return None;
    }
    let k = n.len().div_ceil(8);
    let nl = from_be(&n, k);
    let xl = from_be(&x, k);
    if ge(&xl, &nl) {
        return None;
    }
    let m = Mont::new(nl);
    Some(to_be(&m.pow(&xl, exp), n.len()))
}

/// EMSA-PKCS1-v1_5 encoding of SHA-256(msg) for a `k`-byte modulus.
fn emsa(msg: &[u8], k: usize) -> Vec<u8> {
    let h = Sha256::digest(msg);
    let t_len = SHA256_PREFIX.len() + h.len();
    let mut em = vec![0u8, 1];
    em.extend(std::iter::repeat_n(0xffu8, k.saturating_sub(t_len + 3)));
    em.push(0);
    em.extend_from_slice(&SHA256_PREFIX);
    em.extend_from_slice(&h);
    em
}

/// RS256 signature of `msg` with the test key.
pub fn sign_rs256(msg: &[u8]) -> Vec<u8> {
    let n = test_n();
    modpow(&emsa(msg, n.len()), &key_part(D_B64), &n).unwrap_or_default()
}

/// Verify an RS256 signature against a big-endian modulus and exponent.
pub fn verify_rs256(n: &[u8], e: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let n: Vec<u8> = n.iter().skip_while(|&&b| b == 0).copied().collect();
    if sig.len() != n.len() || n.len() < 256 {
        return false;
    }
    modpow(sig, e, &n).is_some_and(|m| m == emsa(msg, n.len()))
}

/// A compact JWS (RFC 7515 §7.1): `b64url(header).b64url(claims).b64url(RS256 signature)`, JSON with sorted keys.
pub fn jwt_rs256(header: &Value, claims: &Value) -> String {
    let input = format!(
        "{}.{}",
        b64url(super::canon::to_string(header).as_bytes()),
        b64url(super::canon::to_string(claims).as_bytes())
    );
    let sig = sign_rs256(input.as_bytes());
    format!("{input}.{}", b64url(&sig))
}

/// Verify a compact RS256 JWS; its header and claims when the signature holds and `alg` is RS256.
pub fn jwt_verify_rs256(token: &str, n: &[u8], e: &[u8]) -> Option<(Value, Value)> {
    let mut it = token.split('.');
    let (h, c, s) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    let header: Value = serde_json::from_slice(&b64url_decode(h)?).ok()?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return None;
    }
    let claims: Value = serde_json::from_slice(&b64url_decode(c)?).ok()?;
    let sig = b64url_decode(s)?;
    verify_rs256(n, e, format!("{h}.{c}").as_bytes(), &sig).then_some((header, claims))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc7515_a2_known_answer() {
        let want = b64url_decode(&A2_SIG_B64.concat()).unwrap();
        let got = sign_rs256(A2_SIGNING_INPUT.as_bytes());
        assert_eq!(
            got, want,
            "PKCS#1 v1.5 is deterministic: the RFC's own signature"
        );
        assert!(verify_rs256(
            &test_n(),
            &test_e(),
            A2_SIGNING_INPUT.as_bytes(),
            &want
        ));
        let mut bad = want.clone();
        bad[100] ^= 1;
        assert!(!verify_rs256(
            &test_n(),
            &test_e(),
            A2_SIGNING_INPUT.as_bytes(),
            &bad
        ));
        let mut msg = A2_SIGNING_INPUT.as_bytes().to_vec();
        msg[3] ^= 1;
        assert!(!verify_rs256(&test_n(), &test_e(), &msg, &want));
        // The RFC's compact JWS verifies through the JWT path too.
        let jws = format!("{A2_SIGNING_INPUT}.{}", A2_SIG_B64.concat());
        let (h, c) = jwt_verify_rs256(&jws, &test_n(), &test_e()).unwrap();
        assert_eq!(
            (h["alg"].as_str(), c["iss"].as_str()),
            (Some("RS256"), Some("joe"))
        );
    }

    #[test]
    fn base64url_round_trips() {
        for len in 0..40usize {
            let b: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            let s = b64url(&b);
            assert!(!s.contains('=') && !s.contains('+') && !s.contains('/'));
            assert_eq!(b64url_decode(&s).unwrap(), b, "len {len}");
        }
        assert_eq!(b64url(b"\xfb\xff"), "-_8");
        assert!(b64url_decode("a").is_none());
        assert!(b64url_decode("ab+c").is_none());
        assert_eq!(b64url_decode("AQAB").unwrap(), vec![1, 0, 1]);
        assert_eq!(b64url(&test_e()), "AQAB");
    }

    #[test]
    fn jwt_round_trip_and_tamper() {
        let t = jwt_rs256(
            &json!({"alg": "RS256", "kid": TEST_KID, "typ": "JWT"}),
            &json!({"sub": "x"}),
        );
        let (h, c) = jwt_verify_rs256(&t, &test_n(), &test_e()).unwrap();
        assert_eq!(
            (h["kid"].as_str(), c["sub"].as_str()),
            (Some(TEST_KID), Some("x"))
        );
        let parts: Vec<&str> = t.split('.').collect();
        let forged = format!("{}.{}.{}", parts[0], b64url(br#"{"sub":"y"}"#), parts[2]);
        assert!(jwt_verify_rs256(&forged, &test_n(), &test_e()).is_none());
        let none_alg = format!("{}.{}.{}", b64url(br#"{"alg":"none"}"#), parts[1], parts[2]);
        assert!(jwt_verify_rs256(&none_alg, &test_n(), &test_e()).is_none());
        let jwk = test_jwk();
        assert_eq!(
            b64url_decode(jwk["n"].as_str().unwrap()).unwrap().len(),
            256
        );
    }
}
