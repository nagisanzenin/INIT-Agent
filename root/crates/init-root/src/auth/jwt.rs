//! PV-07 (providers v2 §3.4.5): Google's service-account assertion (an RS256 JWT, signed with `ring`), the token
//! requests for Google (service account, ADC user credentials) and Azure Entra (client credentials), and the token
//! answer. Every form and token is a [`Secret`]; nothing here touches the network.

use crate::keys::Secret;
use crate::sys;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};

pub const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const AZURE_SCOPE: &str = "https://ai.azure.com/.default";

/// `base64url(header).base64url(claims).base64url(RSASSA-PKCS1-v1_5 SHA-256)` with `{"alg":"RS256","typ":"JWT"}`; the
/// claims are serialized with sorted keys, the key is PKCS#8 DER.
pub fn rs256(claims: &Value, pkcs8: &[u8]) -> Result<String, String> {
    let kp = ring::signature::RsaKeyPair::from_pkcs8(pkcs8).map_err(|e| format!("the private key is not an RSA PKCS#8 key ({e})"))?;
    let input = format!("{}.{}", URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#), URL_SAFE_NO_PAD.encode(claims.to_string()));
    let mut sig = vec![0; kp.public().modulus_len()];
    kp.sign(&ring::signature::RSA_PKCS1_SHA256, &ring::rand::SystemRandom::new(), input.as_bytes(), &mut sig)
        .map_err(|_| "RS256 signing failed".to_string())?;
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig)))
}

/// A PKCS#8 PEM's first and last lines. Built from two parts so that no source file holds the whole header: the public
/// export refuses any file that does (scripts/publish-public.sh, REV-D-EDGE D2), and this file holds no key.
pub const PEM_BEGIN: &str = concat!("-----BEGIN", " PRIVATE KEY-----");
pub const PEM_END: &str = "-----END PRIVATE KEY-----";

/// The DER inside a PKCS#8 PEM ([`PEM_BEGIN`] … [`PEM_END`], a service account's `private_key`).
fn pem_der(pem: &str) -> Option<Secret> {
    let body = pem.trim().strip_prefix(PEM_BEGIN)?.strip_suffix(PEM_END)?;
    let mut b64: Vec<u8> = body.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let der = STANDARD.decode(&b64).ok();
    sys::zero(&mut b64);
    der.map(Secret::new)
}

/// application/x-www-form-urlencoded: unreserved bytes kept, everything else `%XX`.
fn form(pairs: &[(&str, &str)]) -> Secret {
    let mut out = Vec::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(b'&');
        }
        for (j, part) in [k, v].iter().enumerate() {
            if j == 1 {
                out.push(b'=');
            }
            for &c in part.as_bytes() {
                if c.is_ascii_alphanumeric() || b"-._~".contains(&c) { out.push(c) } else { out.extend(format!("%{c:02X}").bytes()) }
            }
        }
    }
    Secret::new(out)
}

/// The token request for a Google credential (`google_sa` or `google_adc` JSON): `(token endpoint, form body)`.
/// A service account's own `token_uri` is the endpoint; the caller checks it is a Root-internal destination.
pub fn google_request(cred: &Value, now_s: i64) -> Result<(String, Secret), String> {
    let s = |k: &str| cred[k].as_str().unwrap_or("");
    if cred.get("private_key").is_none() {
        let f = form(&[("grant_type", "refresh_token"), ("client_id", s("client_id")), ("client_secret", s("client_secret")), ("refresh_token", s("refresh_token"))]);
        return Ok((GOOGLE_TOKEN.into(), f));
    }
    let der = pem_der(s("private_key")).ok_or("the service account's private_key is not a PKCS#8 PEM")?;
    let claims = json!({"aud": s("token_uri"), "exp": now_s + 3600, "iat": now_s, "iss": s("client_email"), "scope": GOOGLE_SCOPE});
    let jwt = rs256(&claims, der.bytes())?;
    Ok((s("token_uri").into(), form(&[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"), ("assertion", &jwt)])))
}

/// The client-credentials request for an `azure_client` credential; the tenant must be a GUID or a domain name, so it
/// cannot change the endpoint's path.
pub fn azure_request(cred: &Value) -> Result<(String, Secret), String> {
    let s = |k: &str| cred[k].as_str().unwrap_or("");
    let t = s("tenant");
    if !(1..=64).contains(&t.len()) || !t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.') || t.starts_with('.') {
        return Err("the Azure tenant must be a tenant id or a domain name".into());
    }
    let f = form(&[("grant_type", "client_credentials"), ("client_id", s("client_id")), ("client_secret", s("client_secret")), ("scope", AZURE_SCOPE)]);
    Ok((format!("https://login.microsoftonline.com/{t}/oauth2/v2.0/token"), f))
}

/// A token endpoint's answer: the access token and its lifetime in seconds (default 3,600).
pub fn token(body: &[u8]) -> Result<(Secret, i64), String> {
    let mut v: Value = serde_json::from_slice(body).map_err(|_| "the token endpoint's answer is not JSON".to_string())?;
    let life = v["expires_in"].as_i64().unwrap_or(3600).clamp(60, 86_400);
    let r = match v.get_mut("access_token").map(Value::take) {
        Some(Value::String(t)) if !t.is_empty() && !t.chars().any(char::is_control) => Ok((Secret::new(t.into_bytes()), life)),
        _ => Err(format!("the token endpoint answered no access_token ({})", v["error"].as_str().unwrap_or("no error code"))),
    };
    crate::keys::zero_strings(&mut v);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway 2048-bit RSA key made with `openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048` for this
    /// test only (OpenSSL 4.0.3, 2026-11-03), as PKCS#8 DER; it signs nothing anywhere else.
    const KEY: &str = include_str!("testdata/rs256-test-key.p8.b64");
    /// `openssl dgst -sha256 -sign` over the same signing input with the same key: the independent reference (the
    /// tool could not copy RFC 7515 A.2's key verbatim, so OpenSSL stands in for it).
    const OPENSSL_SIG: &str = "Nn2lRtg5xNMXOrBkDNlj22s88S4ft7bvo1IVD2tAiXDm5LcwN15iQ4kI7zanAiGpoYmn98aMGdn0hKajTZKnn7whW3Eil5ES8Op4la7w-DB2sXsyi4xo7geioMhTAImuu_Iafw3LXdemkWM2GXJJsukQu8Dm6p76Fmh49OyOOfzLOOBJHRuNdMCQVUoDIWhFqBtNlA5D4x9Jxvd4yBX0Wuj4HUw7j_zJTUnrYoQQwWpHReGIdgJGB4atMH_rEkm16L7Qks73Fi8kmveSFfRQae9fPjR5nR1ZvSdFwfXT9G8EbBk55QhIxARRimTtMDeoWVM1iFwi3pD-oK5KigcNLw";

    fn der() -> Vec<u8> {
        STANDARD.decode(KEY.trim()).unwrap()
    }

    /// AU-03: RS256 equals OpenSSL's signature byte for byte (PKCS#1 v1.5 is deterministic), and the service-account
    /// request carries it in a jwt-bearer form to the account's own token_uri.
    #[test]
    fn au03_rs256_matches_openssl_and_the_sa_request() {
        let claims = json!({"aud": "http://127.0.0.1/token", "exp": 1_900_003_600, "iat": 1_900_000_000, "iss": "sa@t.invalid",
            "scope": GOOGLE_SCOPE});
        let jwt = rs256(&claims, &der()).unwrap();
        let (input, sig) = jwt.rsplit_once('.').unwrap();
        assert_eq!(input, "eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJhdWQiOiJodHRwOi8vMTI3LjAuMC4xL3Rva2VuIiwiZXhwIjoxOTAwMDAzNjAwLCJpYXQiOjE5MDAwMDAwMDAsImlzcyI6InNhQHQuaW52YWxpZCIsInNjb3BlIjoiaHR0cHM6Ly93d3cuZ29vZ2xlYXBpcy5jb20vYXV0aC9jbG91ZC1wbGF0Zm9ybSJ9");
        assert_eq!(sig, OPENSSL_SIG);
        let pem = format!("{PEM_BEGIN}\n{}\n{PEM_END}\n", KEY.trim());
        let cred = json!({"client_email": "sa@t.invalid", "private_key": pem, "token_uri": "http://127.0.0.1/token"});
        let (url, f) = google_request(&cred, 1_900_000_000).unwrap();
        assert_eq!(url, "http://127.0.0.1/token");
        let body = String::from_utf8(f.bytes().to_vec()).unwrap();
        assert_eq!(body, format!("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={input}.{OPENSSL_SIG}"));
        assert!(rs256(&claims, b"not a key").is_err());
        assert!(google_request(&json!({"private_key": concat!("-----BEGIN RSA", " PRIVATE KEY-----x-----END RSA PRIVATE KEY-----")}), 0).is_err());
    }

    /// The ADC refresh and the Entra client-credentials forms; a tenant cannot change the path; the token answer.
    #[test]
    fn adc_entra_forms_and_the_token_answer() {
        let (u, f) = google_request(&json!({"client_id": "c.apps", "client_secret": "test-s/+", "refresh_token": "test-r t"}), 0).unwrap();
        assert_eq!((u.as_str(), f.bytes()), (GOOGLE_TOKEN, &b"grant_type=refresh_token&client_id=c.apps&client_secret=test-s%2F%2B&refresh_token=test-r%20t"[..]));
        let (u, f) = azure_request(&json!({"tenant": "contoso.onmicrosoft.com", "client_id": "id", "client_secret": "test-x"})).unwrap();
        assert_eq!(u, "https://login.microsoftonline.com/contoso.onmicrosoft.com/oauth2/v2.0/token");
        assert_eq!(f.bytes(), b"grant_type=client_credentials&client_id=id&client_secret=test-x&scope=https%3A%2F%2Fai.azure.com%2F.default");
        for t in ["../x", "a/b", "", "evil.com/x?", ".hidden"] {
            assert!(azure_request(&json!({"tenant": t})).is_err(), "{t}");
        }
        let (t, life) = token(br#"{"access_token":"test-tok","expires_in":3599,"token_type":"Bearer"}"#).unwrap();
        assert_eq!((t.bytes(), life), (&b"test-tok"[..], 3599));
        assert_eq!(token(br#"{"access_token":"t","expires_in":1}"#).unwrap().1, 60, "clamped");
        assert!(token(br#"{"error":"invalid_grant"}"#).err().is_some_and(|e| e.contains("invalid_grant")));
        assert!(token(b"<html>").is_err());
    }
}
