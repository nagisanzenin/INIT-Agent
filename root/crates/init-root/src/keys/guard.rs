//! The line guard (providers v2 §3.4.3): an owner line that holds a credential is not queued, echoed, relayed or
//! logged. Two checks: a stored secret anywhere in the line ([`holds`]), and a hand-written scan for well-known key
//! prefixes and JWT shapes ([`shaped`]; the Root has no regex crate). A false positive costs the owner one rephrase;
//! a leaked key costs a revocation.

/// `sk-` covers `sk-ant-`, `sk-or-` and `sk-proj-`: `-` is a key character.
const PREFIXES: [&[u8]; 10] = [b"sk-", b"xai-", b"gsk_", b"AIza", b"AKIA", b"ASIA", b"ghp_", b"github_pat_", b"glpat-", b"hf_"];

fn key_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// `(?:^|\W)(sk-|xai-|gsk_|AIza|AKIA|ASIA|ghp_|github_pat_|glpat-|hf_)[A-Za-z0-9_-]{20,}`, or a JWT: `eyJ` at a word
/// start, then key characters and dots, at least two dots, more than 100 characters. A word starts at the line's
/// start or after any character a key cannot hold, so `KEY=sk-…` and `"sk-…"` match too: a superset of the
/// design's `(?:^|\s)`.
pub fn shaped(text: &str) -> bool {
    let b = text.as_bytes();
    (0..b.len()).filter(|&i| i == 0 || !key_char(b[i - 1])).any(|i| {
        let w = &b[i..];
        let run = |from: usize, dots: bool| w[from..].iter().take_while(|c| key_char(**c) || (dots && **c == b'.')).count();
        let key = PREFIXES.iter().any(|p| w.starts_with(p) && run(p.len(), false) >= 20);
        let jwt = w.starts_with(b"eyJ") && {
            let n = run(0, true);
            n > 100 && w[..n].iter().filter(|c| **c == b'.').count() >= 2
        };
        key || jwt
    })
}

/// A stored secret of at least 8 bytes occurs in `text` (shorter ones would match ordinary words).
pub fn holds(text: &[u8], secret: &[u8]) -> bool {
    secret.len() >= 8 && text.windows(secret.len()).any(|w| w == secret)
}

/// PV-20 S5: the secret fields of a structured credential, which the store keeps as one JSON object (keys/mod.rs
/// `encode`: `aws`, `azure_client`, `google_sa`, `google_adc`), and of an AWS `credential_process` answer a `command`
/// returned (the token cache).
const FIELDS: [&str; 9] = ["access_key_id", "secret_access_key", "session_token", "client_secret", "refresh_token", "private_key",
    "AccessKeyId", "SecretAccessKey", "SessionToken"];

/// [`holds`] for a stored value: the whole value, and for a JSON object each of its secret fields on its own, so a
/// line holding only the AWS secret key, the Azure client secret or the Google refresh token is caught too. A PEM
/// private key is compared line by line (16 bytes or more), without its public `-----BEGIN …-----` lines.
pub fn holds_stored(text: &[u8], stored: &[u8]) -> bool {
    if holds(text, stored) {
        return true;
    }
    let Some(mut v) = stored.first().filter(|b| **b == b'{').and_then(|_| serde_json::from_slice::<serde_json::Value>(stored).ok()) else { return false };
    let hit = FIELDS.iter().filter_map(|f| v.get(*f).and_then(serde_json::Value::as_str)).any(|s| {
        holds(text, s.as_bytes()) || s.lines().map(str::trim).filter(|l| l.len() >= 16 && !l.starts_with("-----")).any(|l| holds(text, l.as_bytes()))
    });
    super::zero_strings(&mut v);
    hit
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KS-06 (the scan half; tests/keys.rs runs the whole guard through owner.sock).
    #[test]
    fn ks06_prefixes_jwt_and_the_19_character_tail() {
        let tail = "A1b2C3d4E5f6G7h8I9j0"; // 20 key characters
        for p in ["sk-", "sk-ant-", "sk-or-", "sk-proj-", "xai-", "gsk_", "AIza", "AKIA", "ASIA", "ghp_", "github_pat_", "glpat-", "hf_"] {
            assert!(shaped(&format!("{p}{tail}")), "{p} at the start");
            assert!(shaped(&format!("my key is {p}{tail} thanks")), "{p} after a space");
            assert!(shaped(&format!("export KEY={p}{tail}")), "{p} after =");
            if !p.starts_with("sk-") || p.len() == 3 {
                // `sk-ant-`, `sk-or-` and `sk-proj-` match through `sk-` with 19 more (as the design's regex does)
                assert!(!shaped(&format!("x {p}{}", &tail[..19])), "{p} with a 19-character tail");
            }
            assert!(!shaped(&format!("x{p}{tail}")), "{p} inside a word");
        }
        let jwt = format!("eyJhbGciOiJSUzI1NiJ9.{}.{}", "e".repeat(60), "s".repeat(40));
        assert!(jwt.len() > 100 && shaped(&format!("token: {jwt}")));
        assert!(!shaped(&format!("eyJ{}", "a".repeat(120))), "one part, no dots");
        assert!(!shaped("eyJhbGciOiJIUzI1NiJ9.e30.sig"), "100 characters or fewer");
        assert!(!shaped("ask- the model about sk-learn and AKIA ids; hf_ hub"), "prose");
        assert!(holds(b"the key is test-0123456789", b"test-0123456789") && !holds(b"test-k is short", b"test-k"));
        assert!(!holds(b"nothing here", b"test-0123456789"));
    }

    /// PV-20 S5 (KS-06's stored half): each secret field of a structured credential, alone in a line, is caught; its
    /// public fields (ids, the tenant, the service account's address, a PEM header) are not.
    #[test]
    fn ks06_each_secret_field_of_a_structured_credential() {
        let pem = format!("{}\ntest-MIIEvQIBADANBgkqhkiG9w0BAQEFAASC\ntest-BKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj\n{}\n", crate::auth::jwt::PEM_BEGIN,
            crate::auth::jwt::PEM_END);
        let stored = [
            (r#"{"access_key_id":"test-AKIDEXAMPLE01","secret_access_key":"test-wJalrXUtnFEMI-K7MDENG","session_token":"test-FwoGZXIvYXdzEJr"}"#,
                &["test-AKIDEXAMPLE01", "test-wJalrXUtnFEMI-K7MDENG", "test-FwoGZXIvYXdzEJr"][..], &["secret_access_key"][..]),
            (r#"{"client_id":"test-00000000-aaaa","client_secret":"test-azure-s3cr3t-value","tenant":"contoso.example"}"#,
                &["test-azure-s3cr3t-value"], &["test-00000000-aaaa", "contoso.example"]),
            (r#"{"client_id":"test-adc-client.apps","client_secret":"test-adc-secret-01","refresh_token":"test-1//0gRefreshTokenValue"}"#,
                &["test-adc-secret-01", "test-1//0gRefreshTokenValue"], &["test-adc-client.apps"]),
            (r#"{"AccessKeyId":"test-ASIAEXAMPLE02","SecretAccessKey":"test-cp-secret-0123","SessionToken":"test-cp-session-01","Version":1}"#,
                &["test-ASIAEXAMPLE02", "test-cp-secret-0123", "test-cp-session-01"], &[])];
        for (s, secret, public) in stored {
            for f in secret {
                assert!(holds_stored(format!("here it is: {f} ok").as_bytes(), s.as_bytes()), "{f} in {s}");
            }
            for f in public {
                assert!(!holds_stored(format!("my {f}").as_bytes(), s.as_bytes()), "{f} is not a secret");
            }
        }
        let sa = serde_json::json!({"client_email": "test@p.iam.invalid", "private_key": pem, "token_uri": "https://oauth2.googleapis.com/token"}).to_string();
        assert!(holds_stored(b"line two: test-BKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj", sa.as_bytes()), "one line of the key's body");
        for public in [crate::auth::jwt::PEM_BEGIN, "test@p.iam.invalid", "https://oauth2.googleapis.com/token"] {
            assert!(!holds_stored(public.as_bytes(), sa.as_bytes()), "{public}");
        }
        assert!(holds_stored(b"the key test-0123456789", b"test-0123456789") && !holds_stored(b"{\"x\":1}", b"{\"x\":1}x"), "a plain key, as before");
    }
}
