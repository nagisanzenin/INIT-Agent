//! PV-07 (providers v2 §3.4.5 "SigV4"; §8 AU-01, AU-02): AWS Signature Version 4 for the Root's Bedrock routes.
//! Pure functions, no clock and no network: the Root passes the wire path, the query, the body it already buffered
//! and the time, and [`sign`] returns the headers to add. HMAC-SHA256 is written here over `sha2` (no new crate).
//!
//! Canonical URI rule (every service the Root signs is non-S3): the path exactly as it goes on the wire is
//! `UriEncode`d once more, `/` kept, so a Bedrock model id sent as `…-v1%3A0` is signed as `…-v1%253A0` (the
//! original path is encoded twice; S3 alone encodes it once). Sources, both AWS's own signers (fetched 2026-11-03):
//! aws-c-auth `include/aws/auth/signing_config.h`, `use_double_uri_encode` ("We assume the uri will be encoded once
//! in preparation for transmission"; S3 turns it off), and aws-sdk-rust `PercentEncodingMode::Double` ("Re-encode the
//! resulting URL (e.g. %30 becomes %2530)"). The old General Reference page that said "URI-encoded twice (except for
//! Amazon S3)" now redirects to the IAM User Guide ("Create a signed AWS API request"), which no longer states it.
//! §3.4.5's "each segment encoded once" describes the wire form, not the canonical URI. No dot-segment
//! normalization: the Root's paths are templates without `.`, `..` or `//`, and a path AWS would normalize
//! differently fails closed (a 403), it never signs another request.
//!
//! Signed headers are §3.4.5's set (`host;x-amz-content-sha256;x-amz-date`, + `x-amz-security-token`), plus
//! `content-type` when the request carries one (v0.6.0, PV-15a). The IAM guide says both that a present `content-type`
//! "must" be added and that only `host` and `x-amz-*` are required; signing it satisfies both readings, as AWS's own
//! signers (botocore, aws-sdk-rust) and the curl command of Anthropic's Bedrock guide do. The Root must not send
//! another `x-amz-*` header unsigned.
//!
//! Verified by vectors (tests): HMAC-SHA256 (RFC 4231 cases 1–7); the canonical query (pairs decoded, re-encoded,
//! sorted by name then value), canonical headers (lowercased, trimmed, runs of spaces collapsed, a repeated name's
//! values joined by `,`), the path encoding of raw bytes (`get-utf8`, `get-space-normalized`), the string to sign,
//! the key chain and a signed session token: AWS's SigV4 test suite as aws-c-auth publishes it. UNVERIFIED against
//! AWS itself: the double encoding of a path that already holds `%XX` (no published vector has one); the Bedrock case
//! is checked only against a second implementation of the documented rule.

use crate::util::{hex, rfc3339, sha256_hex};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write;

/// AWS credentials, borrowed from the credential store for one signing. No `Debug`, `Clone` or `Display`: the secret
/// is never formatted; it reaches only [`hmac_sha256`], as the first key of the chain.
pub struct Creds<'a> {
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
    pub session_token: Option<&'a str>,
}

/// HMAC-SHA256 (RFC 2104): a key longer than SHA-256's 64-byte block is hashed first; the key is zero-padded to the
/// block, then H((K ^ opad) || H((K ^ ipad) || data)). REV-D-ROOT RD-N6: the key block and both padded keys are zeroed
/// before it returns (the key is the secret, or a key of its chain).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let mut d = Sha256::digest(key);
        k[..32].copy_from_slice(&d);
        crate::sys::zero(&mut d);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let (mut ipad, mut opad) = (k.map(|b| b ^ 0x36), k.map(|b| b ^ 0x5c));
    // by slice, so no copy of a padded key is made that this function could not zero
    let inner = Sha256::new().chain_update(&ipad[..]).chain_update(data).finalize();
    let out = Sha256::new().chain_update(&opad[..]).chain_update(inner).finalize().into();
    for b in [&mut k, &mut ipad, &mut opad] {
        crate::sys::zero(b);
    }
    out
}

/// `YYYYMMDDTHHMMSSZ` (UTC) for ms since the Unix epoch: `util::rfc3339`'s digits, the milliseconds dropped.
pub fn amz_date(ms: i64) -> String {
    let d: String = rfc3339(ms).chars().filter(char::is_ascii_digit).take(14).collect();
    let (day, time) = d.split_at(d.len().min(8));
    format!("{day}T{time}Z")
}

/// Signs one request for the Root and returns the headers to add, in this order: `x-amz-date`,
/// `x-amz-content-sha256` (hex SHA-256 of `body`), `x-amz-security-token` (with a session token), `authorization`.
/// `host` is exactly what the `host` header sends; `path` is the wire path, already percent-encoded (a Bedrock model
/// id's `:` as `%3A`); `query` is the raw query string without `?`, or empty; `content_type` is the `content-type`
/// value the request goes with, if any; `amz_date` comes from [`amz_date`].
#[allow(clippy::too_many_arguments)] // AWS's inputs, flat as the Root's caller holds them (lane AUTH's interface)
pub fn sign(method: &str, host: &str, path: &str, query: &str, body: &[u8], content_type: Option<&str>, region: &str, service: &str,
    amz_date: &str, c: &Creds) -> Vec<(&'static str, String)> {
    let payload = sha256_hex(body);
    let mut to_sign = vec![("host", host), ("x-amz-content-sha256", payload.as_str()), ("x-amz-date", amz_date)];
    to_sign.extend(content_type.map(|t| ("content-type", t)));
    to_sign.extend(c.session_token.map(|t| ("x-amz-security-token", t)));
    let (creq, signed) = canonical_request(method, path, query, &to_sign, &payload);
    let auth = authorization(&creq, &signed, region, service, amz_date, c);
    wipe(creq); // RD-N6: it holds the session token
    let mut out = vec![("x-amz-date", amz_date.to_string()), ("x-amz-content-sha256", payload.clone())];
    out.extend(c.session_token.map(|t| ("x-amz-security-token", t.to_string())));
    out.push(("authorization", auth));
    out
}

/// The canonical request (IAM guide, "Create a canonical request") and its signed-header list. `headers` are exactly
/// the headers to sign (the AWS suite's vectors sign other sets than [`sign`] does); `path` and `query` as on the wire.
/// RD-N6: built in one buffer of its final size, so no partial copy of a signed session token is left behind.
fn canonical_request(method: &str, path: &str, query: &str, headers: &[(&str, &str)], payload_hash: &str)
    -> (String, String) {
    let uri = if path.is_empty() { "/".to_string() } else { uri_encode(path.as_bytes(), true) };
    let (lines, signed) = canonical_headers(headers);
    let parts: [&str; 6] = [method, &uri, &canonical_query(query), &lines, &signed, payload_hash];
    let mut s = String::with_capacity(parts.iter().map(|p| p.len() + 1).sum());
    for (i, p) in parts.iter().enumerate() {
        s.push_str(if i == 0 { "" } else { "\n" });
        s.push_str(p);
    }
    wipe(lines);
    (s, signed)
}

/// RD-N6: a string that held a secret, zeroed as it goes.
fn wipe(s: String) {
    crate::sys::zero(&mut s.into_bytes());
}

/// The `authorization` value: the string to sign, the key chain HMAC("AWS4"+secret, date) → region → service →
/// "aws4_request", and the signature over the string to sign.
fn authorization(creq: &str, signed: &str, region: &str, service: &str, amz_date: &str, c: &Creds) -> String {
    let date = amz_date.get(..8).unwrap_or(amz_date);
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let sts = format!("AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}", sha256_hex(creq.as_bytes()));
    // RD-N6: the first key ("AWS4" + secret, sized once, never reallocated) and the chain's last key are zeroed after use
    let mut first = [b"AWS4".as_slice(), c.secret_access_key.as_bytes()].concat();
    let mut k = hmac_sha256(&first, date.as_bytes());
    crate::sys::zero(&mut first);
    for part in [region, service, "aws4_request"] {
        k = hmac_sha256(&k, part.as_bytes());
    }
    let sig = hex(&hmac_sha256(&k, sts.as_bytes()));
    crate::sys::zero(&mut k);
    format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={sig}", c.access_key_id)
}

/// Canonical headers and the signed-header list: names lowercased and sorted, each value trimmed with runs of
/// spaces collapsed to one, a repeated name's values joined by `,` in their order (`get-header-key-duplicate`).
/// RD-N6: the lines are built in one buffer of their final size and the values are zeroed (a session token is one).
fn canonical_headers(headers: &[(&str, &str)]) -> (String, String) {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (n, v) in headers {
        let v = v.trim().split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        m.entry(n.trim().to_ascii_lowercase()).or_default().push(v);
    }
    let mut lines = String::with_capacity(m.iter().map(|(n, v)| n.len() + 2 + v.iter().map(|x| x.len() + 1).sum::<usize>()).sum());
    for (n, v) in &m {
        lines.push_str(n);
        lines.push(':');
        for (i, x) in v.iter().enumerate() {
            lines.push_str(if i == 0 { "" } else { "," });
            lines.push_str(x);
        }
        lines.push('\n');
    }
    let signed = m.keys().map(String::as_str).collect::<Vec<_>>().join(";");
    m.into_values().flatten().for_each(wipe);
    (lines, signed)
}

/// The canonical query: each pair percent-decoded, then `UriEncode`d (so a wire `%E1%88%B4` stays single-encoded),
/// sorted by name and then value. Pairs sort, not joined strings: `Param` before `Param-3`. A bare name gets `=`.
/// A literal `+` is signed as `%2B` (a plus, not a space); the Root encodes spaces as `%20`.
fn canonical_query(query: &str) -> String {
    let mut p: Vec<(String, String)> = query.split('&').filter(|s| !s.is_empty()).map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (uri_encode(&uri_decode(k), false), uri_encode(&uri_decode(v), false))
    }).collect();
    p.sort_unstable();
    p.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

/// AWS `UriEncode`: every byte but the unreserved `A-Z a-z 0-9 - . _ ~` as `%XX` with uppercase hex; `/` kept when
/// `slash` (the path), encoded otherwise (query names and values).
fn uri_encode(s: &[u8], slash: bool) -> String {
    let mut o = String::with_capacity(s.len());
    for &b in s {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (slash && b == b'/') {
            o.push(char::from(b));
        } else {
            let _ = write!(o, "%{b:02X}");
        }
    }
    o
}

/// Decodes `%XX` (two hex digits) only; every other byte, `+` included, is literal.
fn uri_decode(s: &str) -> Vec<u8> {
    let (b, mut o, mut i) = (s.as_bytes(), Vec::with_capacity(s.len()), 0);
    let nib = |j: usize| b.get(j).and_then(|&c| char::from(c).to_digit(16));
    while i < b.len() {
        match (b[i], nib(i + 1), nib(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                o.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                o.push(c);
                i += 1;
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const DATE: &str = "20150830T123600Z";
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    /// The STS example token of the suite's `post-sts-header-before` (its context.json).
    const STS_TOKEN: &str = "AQoDYXdzEPT//////////wEXAMPLEtc764bNrC9SAPBSM22wDOk4x4HIZ8j4FZTwdQWLWsKWHGBuFqwAeMicR\
        XmxfpSPfIeoIYRqTflfKD8YUuwthAx7mSEI/qkPpKPi/kMcGdQrmGdeehM4IC1NtBmUpp2wUE8phUZampKsburEDy0KPkyQDYwT7WZ0wq5VS\
        XDvp75YU9HFvlRd8Tx6q6fE8YQcHNVXAkiY9q6d+xo0rKwT38xVqr7ZD0u0iPPkUL64lIZbqBAz+scqKmlzm8FDrypNC9Yjc8fPOLn9FX9KSYv\
        KTr4rvx3iSIlTJabIQwj2ICCR/oLxBA==";
    /// The token of the suite's `get-vanilla-with-session-token`.
    const HEX_TOKEN: &str = "6e86291e8372ff2a2260956d9b8aae1d763fbf315fa00fa31553b73ebf194267";

    /// AU-01: RFC 4231 §4.2–§4.8, test cases 1–7 (case 5 truncated to 128 bits, as the RFC gives it). The
    /// expected values were re-derived with Python's stdlib `hmac` before they were written here.
    #[test]
    fn hmac_rfc4231() {
        let (k4, k6): (Vec<u8>, [u8; 131]) = ((1..=25).collect(), [0xaa; 131]);
        let cases: [(&[u8], &[u8], &str); 7] = [
            (&[0x0b; 20], b"Hi There", "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"),
            (b"Jefe", b"what do ya want for nothing?",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"),
            (&[0xaa; 20], &[0xdd; 50], "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"),
            (&k4, &[0xcd; 50], "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"),
            (&[0x0c; 20], b"Test With Truncation", "a3b6167473100ee06e0c796c2955552b"),
            (&k6, b"Test Using Larger Than Block-Size Key - Hash Key First",
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"),
            (&k6, b"This is a test using a larger than block-size key and a larger than block-size data. \
                The key needs to be hashed before being used by the HMAC algorithm.",
                "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"),
        ];
        for (i, (k, d, want)) in cases.iter().enumerate() {
            assert_eq!(&hex(&hmac_sha256(k, d))[..want.len()], *want, "RFC 4231 case {}", i + 1);
        }
    }

    /// Signs a suite vector the way the suite's harness does: request.txt's headers and body, plus `X-Amz-Date`,
    /// plus `x-amz-content-sha256` when context.json says `sign_body`, plus the session token when it has one.
    /// Returns the canonical request and the `authorization` value.
    fn suite(req: &str, sign_body: bool, token: Option<&str>) -> (String, String) {
        let (head, body) = req.split_once("\n\n").unwrap_or((req, ""));
        let mut lines = head.lines();
        let (method, rest) = lines.next().unwrap().split_once(' ').unwrap();
        let target = rest.strip_suffix(" HTTP/1.1").unwrap();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let payload = sha256_hex(body.as_bytes());
        let mut h: Vec<(&str, &str)> = lines.map(|l| l.split_once(':').unwrap()).collect();
        h.push(("X-Amz-Date", DATE));
        if sign_body {
            h.push(("x-amz-content-sha256", payload.as_str()));
        }
        h.extend(token.map(|t| ("X-Amz-Security-Token", t)));
        let (creq, signed) = canonical_request(method, path, query, &h, &payload);
        let c = Creds { access_key_id: "AKIDEXAMPLE", secret_access_key: SECRET, session_token: token };
        let auth = authorization(&creq, &signed, "us-east-1", "service", DATE, &c);
        (creq, auth)
    }

    /// AU-02: AWS's SigV4 test suite as AWS's C signer publishes it, github.com/awslabs/aws-c-auth
    /// `tests/aws-signing-test-suite/v4/<name>/` (request.txt, context.json, header-canonical-request.txt,
    /// header-signature.txt; fetched 2026-11-03): AKIDEXAMPLE, us-east-1, service `service`, 20150830T123600Z. Each
    /// signature was also reproduced by an independent stdlib Python signer before it was written here.
    #[test]
    fn aws_suite_vectors() {
        let h = "Host:example.amazonaws.com";
        let vectors = [
            ("get-vanilla", format!("GET / HTTP/1.1\n{h}"), false, None,
                "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"),
            ("get-vanilla-query-order-key-case", format!("GET /?Param2=value2&Param1=value1 HTTP/1.1\n{h}"),
                false, None, "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"),
            ("get-vanilla-query-order-encoded",
                format!("GET /?Param-3=Value3&Param=Value2&%E1%88%B4=Value1 HTTP/1.1\n{h}"),
                false, None, "371d3713e185cc334048618a97f809c9ffe339c62934c032af5a0e595648fcac"),
            ("get-vanilla-query-unreserved",
                format!("GET /?-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz\
                =-._~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz HTTP/1.1\n{h}"),
                false, None, "9c3e54bfcdf0b19771a7f523ee5669cdf59bc7cc0884027167c21bb143a40197"),
            ("get-vanilla-empty-query-key", format!("GET /?Param1=value1 HTTP/1.1\n{h}"), false, None,
                "a67d582fa61cc504c4bae71f336f98b97f1ea3c7a6bfe1b6e45aec72011b9aeb"),
            ("post-vanilla-query", format!("POST /?Param1=value1 HTTP/1.1\n{h}"), false, None,
                "28038455d6de14eafc1f9222cf5aa6f1a96197d7deb8263271d420d138af7f11"),
            ("get-utf8", format!("GET /\u{1234} HTTP/1.1\n{h}"), false, None,
                "8318018e0b0f223aa2bbf98705b62bb787dc9c0e678f255a891fd03141be5d85"),
            ("get-space-normalized", format!("GET /example space/ HTTP/1.1\n{h}"), false, None,
                "652487583200325589f1fba4c7e578f72c47cb61beeca81406b39ddec1366741"),
            ("get-header-value-trim", format!("GET / HTTP/1.1\n{h}\nMy-Header1: value1\nMy-Header2: \"a   b   c\""),
                false, None, "acc3ed3afb60bb290fc8d2dd0098b9911fcaa05412b367055dee359757a9c736"),
            ("get-header-key-duplicate",
                format!("GET / HTTP/1.1\n{h}\nMy-Header1:value2\nMy-Header1:value2\nMy-Header1:value1"),
                false, None, "c9d5ea9f3f72853aea855b47ea873832890dbdd183b4468f858259531a5138ea"),
            ("post-x-www-form-urlencoded",
                format!("POST / HTTP/1.1\nContent-Type:application/x-www-form-urlencoded\n{h}\n\
                Content-Length:13\n\nParam1=value1"),
                true, None, "d3875051da38690788ef43de4db0d8f280229d82040bfac253562e56c3f20e0b"),
            ("post-sts-header-before", format!("POST / HTTP/1.1\n{h}"), false, Some(STS_TOKEN),
                "85d96828115b5dc0cfc3bd16ad9e210dd772bbebba041836c64533a82be05ead"),
            ("get-vanilla-with-session-token", format!("GET / HTTP/1.1\n{h}"), false, Some(HEX_TOKEN),
                "07ec1639c89043aa0e3e2de82b96708f198cceab042d4a97044c66dd9f74e7f8"),
        ];
        let prefix = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=";
        for (name, req, sign_body, token, sig) in &vectors {
            let (_, auth) = suite(req, *sign_body, *token);
            assert!(auth.starts_with(prefix) && auth.ends_with(&format!(", Signature={sig}")), "{name}: {auth}");
        }
        // The suite's header-canonical-request.txt, byte for byte, for the cases that pin each rule.
        let form = "9095672bbd1f56dfc5b65f3e153adc8731a4a654192329106275f4c7b24d0b6e";
        let creqs = [
            (0, format!("GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:{DATE}\n\nhost;x-amz-date\n{EMPTY}")),
            (2, format!("GET\n/\n%E1%88%B4=Value1&Param=Value2&Param-3=Value3\nhost:example.amazonaws.com\n\
                x-amz-date:{DATE}\n\nhost;x-amz-date\n{EMPTY}")),
            (6, format!("GET\n/%E1%88%B4\n\nhost:example.amazonaws.com\nx-amz-date:{DATE}\n\nhost;x-amz-date\n\
                {EMPTY}")),
            (10, format!("POST\n/\n\ncontent-length:13\ncontent-type:application/x-www-form-urlencoded\n\
                host:example.amazonaws.com\nx-amz-content-sha256:{form}\nx-amz-date:{DATE}\n\n\
                content-length;content-type;host;x-amz-content-sha256;x-amz-date\n{form}")),
            (12, format!("GET\n/\n\nhost:example.amazonaws.com\nx-amz-date:{DATE}\nx-amz-security-token:{HEX_TOKEN}\n\n\
                host;x-amz-date;x-amz-security-token\n{EMPTY}")),
        ];
        for (i, want) in &creqs {
            let (name, req, sign_body, token, _) = &vectors[*i];
            assert_eq!(&suite(req, *sign_body, *token).0, want, "{name}");
        }
    }

    /// AU-02, Bedrock shape, through `sign` itself: a model id whose `:` goes on the wire as `%3A`. NOT checked against
    /// AWS: the expected values come from a second implementation of AWS's documented rule (the stdlib Python below,
    /// run with `python3 -I`), so this pins the double encoding (`%3A` signed as `%253A`), the header set and the
    /// token's place, not that Bedrock accepts the signature.
    //
    //   import hashlib as h, hmac, urllib.parse as u
    //   S, D, R, SV = 'wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY', '20150830T123600Z', 'us-east-1', 'bedrock'
    //   body = (b'{"anthropic_version":"bedrock-2023-05-31","max_tokens":16,'
    //           b'"messages":[{"role":"user","content":"hi"}]}')
    //   ph = h.sha256(body).hexdigest()
    //   uri = u.quote('/model/anthropic.claude-3-5-sonnet-20240620-v1%3A0/invoke', safe='/')  # the wire path, again
    //   for tok in (None, '6e86291e8372ff2a2260956d9b8aae1d763fbf315fa00fa31553b73ebf194267'):
    //       hs = [('host', 'bedrock-runtime.us-east-1.amazonaws.com'), ('x-amz-content-sha256', ph)]
    //       hs += [('x-amz-date', D)] + ([('x-amz-security-token', tok)] if tok else [])
    //       hl, names = ''.join(f'{n}:{v}\n' for n, v in hs), ';'.join(n for n, _ in hs)
    //       c = f'POST\n{uri}\n\n{hl}\n{names}\n{ph}'
    //       sts = f'AWS4-HMAC-SHA256\n{D}\n{D[:8]}/{R}/{SV}/aws4_request\n' + h.sha256(c.encode()).hexdigest()
    //       k = ('AWS4' + S).encode()
    //       for m in (D[:8], R, SV, 'aws4_request'): k = hmac.new(k, m.encode(), h.sha256).digest()
    //       print(uri, ph, hmac.new(k, sts.encode(), h.sha256).hexdigest())
    #[test]
    fn bedrock_path_double_encoded() {
        let body = concat!(r#"{"anthropic_version":"bedrock-2023-05-31","max_tokens":16,"#,
            r#""messages":[{"role":"user","content":"hi"}]}"#).as_bytes();
        let host = "bedrock-runtime.us-east-1.amazonaws.com";
        let path = "/model/anthropic.claude-3-5-sonnet-20240620-v1%3A0/invoke";
        let ph = "616eb59224eb795b641b4c541ad9ee8b939a1e8798f73b54fce66bb79ddbb992";
        let scope = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/bedrock/aws4_request";
        for (token, signed, sig) in [
            (None, "host;x-amz-content-sha256;x-amz-date",
                "9233602a562eec71932d5e6a82c7fd6c9c9b6fe8bbd5b859d836b6c9a77fcda2"),
            (Some(HEX_TOKEN), "host;x-amz-content-sha256;x-amz-date;x-amz-security-token",
                "23d593967372d38004ea9236b2e31d2650c651d26d0c3e7f8864274eafdd5577"),
        ] {
            let c = Creds { access_key_id: "AKIDEXAMPLE", secret_access_key: SECRET, session_token: token };
            let got = sign("POST", host, path, "", body, None, "us-east-1", "bedrock", DATE, &c);
            let mut want = vec![("x-amz-date", DATE.to_string()), ("x-amz-content-sha256", ph.to_string())];
            want.extend(token.map(|t| ("x-amz-security-token", t.to_string())));
            want.push(("authorization", format!("{scope}, SignedHeaders={signed}, Signature={sig}")));
            assert_eq!(got, want);
            assert!(got.iter().all(|(_, v)| !v.contains(SECRET)), "the secret is never in a header");
        }
        let (creq, _) = canonical_request("POST", path, "", &[("host", host)], ph);
        assert!(creq.starts_with("POST\n/model/anthropic.claude-3-5-sonnet-20240620-v1%253A0/invoke\n\n"), "{creq}");
    }

    /// AU SigV4 for the PV-15a routes (providers v2 §8 AU-02; build/status/lanes-060/BEDROCK.md): Claude on Bedrock
    /// Mantle (service `bedrock-mantle`) and OpenAI's Responses on bedrock-runtime (service `bedrock`, with a session
    /// token), through `sign` with the request's `content-type`, and once without one. The expected signatures are
    /// curl 8.7.1's own (`--aws-sigv4 "aws:amz:<region>:<service>"`, the form of Anthropic's Bedrock guide), captured
    /// on a loopback listener with `--connect-to`, given the same `x-amz-date` and `x-amz-content-sha256` headers, so
    /// curl signed the same header set: a third implementation, beside the aws-c-auth vectors above. The bodies are the
    /// guide's curl example and AWS's Responses streaming example (with an output cap, which the Root requires); the keys
    /// are AWS's documented example keys. `egress::bedrock_tests` reaches the same two signatures through the registry.
    #[test]
    fn bedrock_routes_match_curl() {
        let mantle = r#"{"max_tokens":1024,"messages":[{"content":"Hello, Claude","role":"user"}],"model":"anthropic.claude-opus-5-5"}"#;
        let runtime = r#"{"input":"Tell me a story","max_output_tokens":1024,"model":"global.openai.gpt-6.1-sol","store":false,"stream":true}"#;
        let date = "20261103T120000Z";
        let cases = [
            ("bedrock-mantle.us-east-1.api.aws", "/anthropic/v1/messages", mantle, Some("application/json"), "us-east-1", "bedrock-mantle", None,
                "content-type;host;x-amz-content-sha256;x-amz-date", "1f780221d7a239df176404316ba9e83f84a23b99c49f3933812ff230895a89c2"),
            ("bedrock-mantle.us-east-1.api.aws", "/anthropic/v1/messages", mantle, None, "us-east-1", "bedrock-mantle", None,
                "host;x-amz-content-sha256;x-amz-date", "a05cc3f24c4c7f3237a9c8284a2d907aac5445d02259b9afdb43e59be6735f41"),
            ("bedrock-runtime.us-west-2.amazonaws.com", "/openai/v1/responses", runtime, Some("application/json"), "us-west-2", "bedrock",
                Some("test-session-token-EXAMPLE"), "content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token",
                "bf837d49b6cad5b804056e893b9058741df83cf4beab5f935a320bf9436092af"),
        ];
        for (host, path, body, ct, region, service, token, signed, sig) in cases {
            let c = Creds { access_key_id: "AKIDEXAMPLE", secret_access_key: SECRET, session_token: token };
            let got = sign("POST", host, path, "", body.as_bytes(), ct, region, service, date, &c);
            let want = format!("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261103/{region}/{service}/aws4_request, SignedHeaders={signed}, Signature={sig}");
            assert_eq!(got.last(), Some(&("authorization", want)), "{service} {ct:?}");
            assert_eq!(got[1], ("x-amz-content-sha256", sha256_hex(body.as_bytes())));
        }
        assert_eq!(sha256_hex(mantle.as_bytes()), "2b517d3669211ba643da0257da1f1925d085d97c3c4d7758373fc68d427ecebf", "the body curl signed");
    }

    /// The documented edge rules that no fetched vector covers: an empty path is `/`; a bare query name gets `=` (the
    /// IAM guide's `acl` example); a wire query is decoded before it is encoded (`%7e` → `~`, `%3a` → `%3A`).
    #[test]
    fn edge_rules() {
        assert!(canonical_request("GET", "", "", &[], EMPTY).0.starts_with("GET\n/\n\n"));
        assert_eq!(canonical_query("acl"), "acl=");
        assert_eq!(canonical_query("b=%7e&a=x%3ay&a=1+2&c=%zz"), "a=1%2B2&a=x%3Ay&b=~&c=%25zz");
        assert_eq!(amz_date(1_440_938_160_999), DATE);
        assert_eq!(amz_date(0), "19700101T000000Z");
    }
}
