//! PV-15a (providers v2 §3.3.3–3.3.4, §3.4.5; §8 CDX-51…52 and AU SigV4 for `bedrock-mantle`): Amazon Bedrock's two
//! routes from the built-in catalog, Claude through Bedrock Mantle's Messages API (`bedrock-mantle`) and OpenAI's
//! models through bedrock-runtime's Responses API (`bedrock`). The registry compiles them with the charter's region and
//! the catalog's SigV4 service; the egress admits only a model the charter prices (the rows ship disabled), polices the
//! body, and `auth::headers` signs what it admitted, to the signature curl gives the same request; the meter settles
//! the recorded streams at the owner's price. The streams are init-testkit's `fixtures/bedrock/` (their sources in
//! `fixtures/SOURCES.toml`); the seed keeps copies, held equal to them here.

use super::classes::{Auth, Class};
use super::money::{self, Ask};
use super::tap::{Family, Tap};
use super::v2_tests::egress;
use super::*;

pub(super) const MANTLE_SSE: &str = include_str!("../../../../../kernel/crates/init-testkit/fixtures/bedrock/mantle-messages-tool.sse");
pub(super) const RUNTIME_SSE: &str = include_str!("../../../../../kernel/crates/init-testkit/fixtures/bedrock/runtime-responses-tool.sse");

/// Both providers: one priced model each, and one Mantle model the charter does not price.
const PROVIDERS: &str = "[providers.bedrock-mantle]\nparams = { region = \"us-east-1\" }\n\
    models = { \"anthropic.claude-opus-5-5\" = 0, \"anthropic.claude-haiku-5-5\" = 0 }\n\
    [providers.bedrock-mantle.price.\"anthropic.claude-opus-5-5\"]\ninput = \"3.00\"\noutput = \"15.00\"\n\
    [providers.bedrock]\nparams = { region = \"us-west-2\" }\nmodels = { \"global.openai.gpt-6.1-sol\" = 0 }\n\
    [providers.bedrock.price.\"global.openai.gpt-6.1-sol\"]\ninput = \"2.00\"\ncached_input = \"0.20\"\noutput = \"10.00\"\n";

/// The curl vectors of `auth::sigv4::tests::bedrock_routes_match_curl`: the bodies, the instant and the signatures.
const MANTLE_BODY: &str = r#"{"max_tokens":1024,"messages":[{"content":"Hello, Claude","role":"user"}],"model":"anthropic.claude-opus-5-5"}"#;
const RUNTIME_BODY: &str = r#"{"input":"Tell me a story","max_output_tokens":1024,"model":"global.openai.gpt-6.1-sol","store":false,"stream":true}"#;
const AT: &str = "2026-11-03T12:00:00Z";
const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

/// The template charter with `extra`'s `[providers.<id>]` entries.
fn charter(extra: &str) -> crate::charter::Charter {
    let cx = crate::charter::Ctx { root_home: Path::new("/init-pv15-no-rh"), init_home: Path::new("/init-pv15-no-ih"), home: Path::new("/init-pv15-no-home") };
    let src = crate::charter::template().replace("REPLACE ME: what INIT is for, in your words.", "PV-15a's test charter");
    let mut ch = crate::charter::parse(&src, &cx).map_err(|e| e.iter().map(|f| f.msg.clone()).collect::<Vec<_>>()).unwrap().0;
    ch.providers = toml::from_str::<toml::Table>(extra).unwrap()["providers"].as_table().unwrap().clone();
    ch
}

/// The registry's classes for the template charter plus `extra`, against the built-in catalog; C20's findings.
fn compiled(extra: &str) -> (BTreeMap<String, Class>, Vec<String>) {
    let (cs, f) = registry::classes(&charter(extra), &crate::catalog::embedded());
    (cs, f.iter().map(|f| format!("{} {}: {}", f.rule, f.key, f.msg)).collect())
}

fn at() -> i64 {
    crate::util::parse_rfc3339(AT).unwrap()
}

/// The egress's admission of one POST, as `handle` runs it.
fn check(e: &Egress, target: &str, body: &str, headers: &[(&str, &str)]) -> Result<Admit, (&'static str, String)> {
    let h = Head { method: "POST".into(), target: target.into(), close: true, headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() };
    let mut g = lock(&e.st);
    let (cfg, m) = &mut *g;
    e.check(cfg, m, &h, body.as_bytes(), at()).map_err(|(_, r)| (r.code, r.msg))
}

/// CDX-51/52 (the Root's half): the catalog's two Bedrock providers compile from a charter that names a region, with
/// the catalog's host, route, dialect and SigV4 service; a model the charter does not price is the one finding, with
/// the row's reason; `command` with AWS `credential_process` output gets the same region and service.
#[test]
fn cdx_51_52_the_catalog_s_bedrock_providers_compile() {
    let (cs, f) = compiled(PROVIDERS);
    assert_eq!(f.len(), 1, "{f:?}");
    assert!(f[0].starts_with("C20 providers.bedrock-mantle.models.anthropic.claude-haiku-5-5: cannot be admitted: bedrock-mantle/anthropic.claude-haiku-5-5 \
        is disabled in the catalog: no official Amazon Bedrock price was read"), "{f:?}");
    let ps = &cs["providers"].providers;
    for (id, host, service, path, family, dialect) in [
        ("bedrock-mantle", "bedrock-mantle.us-east-1.api.aws:443", "bedrock-mantle", "anthropic/v1/messages", Family::Messages, "bedrock-mantle"),
        ("bedrock", "bedrock-runtime.us-west-2.amazonaws.com:443", "bedrock", "openai/v1/responses", Family::Responses, "bedrock-openai"),
    ] {
        let p = &ps[id];
        assert_eq!((p.host.as_str(), p.base_path.as_str(), p.auth, p.params.region.as_deref(), p.params.service.as_deref()),
            (host, "", Auth::AwsSigv4, Some(if id == "bedrock" { "us-west-2" } else { "us-east-1" }), Some(service)), "{id}");
        let r: Vec<(&str, &str, bool, Family, Option<&str>)> = p.routes.iter().map(|r| (r.method.as_str(), r.path.as_str(), r.billed, r.family, r.dialect.as_deref())).collect();
        assert_eq!(r, [("POST", path, true, family, Some(dialect))], "{id}: one billed route, no free one");
    }
    let reg = ps["bedrock-mantle"].reg.as_ref().unwrap();
    assert_eq!(reg.geo, ["regional_endpoint"], "a region names a regional endpoint");
    let g = &reg.models["anthropic.claude-opus-5-5"];
    assert_eq!((g.owner, g.off.as_deref(), g.row.as_deref(), g.md.input, g.md.output), (true, None, Some("bedrock-mantle/anthropic.claude-opus-5-5"), 3_000_000, 15_000_000));
    assert!(reg.models["anthropic.claude-haiku-5-5"].off.is_some());
    // the owner's SSO path: a program printing credential_process JSON, signed for the same region and service
    let (cs, f) = compiled(&PROVIDERS.replacen("params = { region = \"us-east-1\" }\n",
        "params = { region = \"us-east-1\" }\nauth = \"command\"\ncommand = { argv = [\"/usr/bin/false\"], format = \"aws-credential-process\" }\n", 1));
    assert_eq!(f.len(), 1, "{f:?}");
    let p = &cs["providers"].providers["bedrock-mantle"].params;
    assert!(p.command.as_ref().is_some_and(|c| c.aws) && p.service.as_deref() == Some("bedrock-mantle") && p.region.as_deref() == Some("us-east-1"));
    // the region is the charter's and names a host, so it is required and cannot carry a dot
    let region = "params = { region = \"us-east-1\" }\n";
    for (src, why) in [(PROVIDERS.replacen(region, "", 1), "needs param \"region\""),
        (PROVIDERS.replacen(region, "params = { region = \"us-east-1.evil.com\" }\n", 1), "takes the params [region]")] {
        let (cs, f) = compiled(&src);
        assert!(f.iter().any(|x| x.contains(why)) && !cs["providers"].providers.contains_key("bedrock-mantle"), "{why}: {f:?}");
    }
}

/// CDX-51/52 and AU SigV4 for `bedrock-mantle` (the egress's half): a priced model is admitted to the catalog's https
/// URL with the provider's SigV4 parameters, and `auth::headers` signs what was admitted, `content-type` included, to
/// exactly the signature curl's own signer gives that request (`auth::sigv4::tests::bedrock_routes_match_curl`); the
/// §3.5.3 rows hold on both routes (a stored or background Responses request, a provider beta, server-side state).
#[test]
fn cdx_51_52_admission_and_signature_through_the_registry() {
    let (cs, f) = compiled(PROVIDERS);
    assert_eq!(f.len(), 1);
    let e = egress(cs, crate::catalog::embedded());
    for (id, token) in [("bedrock-mantle", None), ("bedrock", Some("test-session-token-EXAMPLE"))] {
        let cred = json!({"access_key_id": "AKIDEXAMPLE", "secret_access_key": SECRET, "session_token": token});
        lock(&e.st).0.keys.insert(id.into(), Arc::new(Secret::new(cred.to_string().into_bytes())));
    }
    let ct = [("content-type", "application/json")];
    for (target, body, url, scope, signed, sig) in [
        ("/bedrock-mantle/anthropic/v1/messages", MANTLE_BODY, "https://bedrock-mantle.us-east-1.api.aws/anthropic/v1/messages", "us-east-1/bedrock-mantle",
            "content-type;host;x-amz-content-sha256;x-amz-date", "1f780221d7a239df176404316ba9e83f84a23b99c49f3933812ff230895a89c2"),
        ("/bedrock/openai/v1/responses", RUNTIME_BODY, "https://bedrock-runtime.us-west-2.amazonaws.com/openai/v1/responses", "us-west-2/bedrock",
            "content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token", "bf837d49b6cad5b804056e893b9058741df83cf4beab5f935a320bf9436092af"),
    ] {
        let a = check(&e, target, body, &ct).unwrap_or_else(|r| panic!("{target}: {r:?}"));
        assert_eq!(a.url, url);
        assert!(a.reserved > 0 && a.price.as_ref().is_some_and(|p| p.owner.is_some()), "{target}: reserved at the owner's price");
        let (kind, key, params) = a.auth.clone().unwrap();
        assert_eq!(kind, Auth::AwsSigv4);
        let r = crate::auth::Req { provider: a.provider.as_deref().unwrap(), kind, region: params.region.as_deref(), service: params.service.as_deref(),
            command: params.command.as_ref(), method: "POST", url: &a.url, body: body.as_bytes(), content_type: Some("application/json"), now_ms: at() };
        let hs = crate::auth::headers(&r, &key, &e.tokens).unwrap();
        let get = |n: &str| hs.iter().find(|x| x.0 == n).map(|x| x.1.to_str().unwrap().to_string());
        assert_eq!(get("authorization"), Some(format!("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261103/{scope}/aws4_request, SignedHeaders={signed}, Signature={sig}")));
        assert_eq!((get("x-amz-date").as_deref(), get("x-amz-security-token").is_some()), (Some("20261103T120000Z"), target.starts_with("/bedrock/")));
        assert!(hs.iter().all(|(_, v)| !v.to_str().unwrap().contains(SECRET)));
    }
    let refused = |target: &str, body: &str, headers: &[(&str, &str)]| check(&e, target, body, headers).map(|_| ()).map_err(|r| r.0);
    let mantle = "/bedrock-mantle/anthropic/v1/messages";
    let haiku = MANTLE_BODY.replace("claude-opus-5-5", "claude-haiku-5-5");
    assert_eq!(refused(mantle, &haiku, &ct), Err("class.unpriced"), "a disabled row the charter does not price");
    assert_eq!(refused(mantle, MANTLE_BODY, &[("anthropic-beta", "thinking-binding-controls-2026-08-01, oauth-2025-04-20")]), Err("class.header"));
    assert_eq!(refused(mantle, &MANTLE_BODY.replacen('{', "{\"container\":\"c1\",", 1), &ct), Err("class.provider_tool"));
    assert_eq!(refused("/bedrock-mantle/v1/messages", MANTLE_BODY, &ct), Err("class.path"), "only the catalog's route");
    assert_eq!(refused("/bedrock-mantle/anthropic/v1/messages/count_tokens", MANTLE_BODY, &ct), Err("class.path"));
    let runtime = "/bedrock/openai/v1/responses";
    assert_eq!(refused(runtime, &RUNTIME_BODY.replace("global.openai.gpt-6.1-sol", "anthropic.claude-opus-5-5"), &ct), Err("class.model"), "the other provider's model");
    assert_eq!(refused(runtime, &RUNTIME_BODY.replace("\"store\":false,", ""), &ct), Err("class.policy"), "Bedrock stores 30 days unless store is false");
    assert_eq!(refused(runtime, &RUNTIME_BODY.replacen('{', "{\"background\":true,", 1), &ct), Err("class.provider_tool"));
    assert_eq!(refused(runtime, &RUNTIME_BODY.replacen('{', "{\"previous_response_id\":\"resp_1\",", 1), &ct), Err("class.provider_tool"));
    assert_eq!(refused(runtime, &RUNTIME_BODY.replace(",\"max_output_tokens\":1024", ""), &ct), Err("request.output_limit"));
}

/// CDX-51/52 and MT (the meter): the recorded streams through the Root's tap and the settlement at the price the
/// request was admitted with, the charter's: Mantle's stream is Messages' (input 472, output 89, cumulative), and
/// bedrock-runtime's usage is OpenAI's, `cached_tokens` and `cache_write_tokens` inside `input_tokens` (AWS: "input_tokens
/// includes tokens read from and written to cache"). Hand-computed: 472 × 3 + 89 × 15 = 2,751 µUSD; (2,048 − 1,920) × 2
/// + 1,920 × 0.20 + 256 × 10 = 3,200 µUSD.
#[test]
fn cdx_51_52_recorded_streams_settle_at_the_owner_s_price() {
    let e = egress(compiled(PROVIDERS).0, crate::catalog::embedded());
    for (target, body, family, sse, (input, cache_read, output), finish, cost) in [
        ("/bedrock-mantle/anthropic/v1/messages", MANTLE_BODY, Family::Messages, MANTLE_SSE, (472, 0, 89), "tool_use", 2_751),
        ("/bedrock/openai/v1/responses", RUNTIME_BODY, Family::Responses, RUNTIME_SSE, (2_048, 1_920, 256), "tool_use", 3_200),
    ] {
        let a = check(&e, target, body, &[]).unwrap();
        assert_eq!(a.family, family);
        let p = a.price.as_ref().unwrap();
        let mut tap = Tap::new(family, true);
        for chunk in sse.as_bytes().chunks(7) { // the relay's reads split frames anywhere
            tap.feed(chunk);
        }
        let reported = tap.mods();
        let (usage, fin) = tap.finish();
        let u = usage.unwrap();
        assert_eq!((u.input, u.cache_read, u.cache_write, u.output, fin), (input, cache_read, 0, output, Some(finish)), "{target}");
        let s = money::book(Some(&u), p, &Ask { family, t_admit: at(), t_end: at(), mods: &[], reported: &reported, hold: a.reserved, max_out: a.max_out,
            ok: true, clock_ok: true, floors: None, w12: false });
        assert_eq!((s.cost, s.flags.clone()), (cost, vec![]), "{target}");
        assert!(s.cost <= a.reserved, "{target}: within its hold");
    }
}

/// The seed's copies of the fixtures (`seed/src/provider/testdata/bedrock/`, which the body's CDX-51/52 decode: the
/// installed body's gate has no kernel tree) are the testkit's, byte for byte.
#[test]
fn the_seed_s_bedrock_fixtures_are_the_testkit_s() {
    assert_eq!(include_str!("../../../../../seed/src/provider/testdata/bedrock/mantle-messages-tool.sse"), MANTLE_SSE);
    assert_eq!(include_str!("../../../../../seed/src/provider/testdata/bedrock/runtime-responses-tool.sse"), RUNTIME_SSE);
}

/// The seed's view fixture for its CDX-51/52 (`seed/src/provider/testdata/catalog/view-bedrock.json`) is this Root's
/// published view of the two Bedrock providers and their models under `PROVIDERS`' owner prices (regenerate with
/// UPDATE_GOLDEN=1), so the body boots from the rows the Root really publishes; and the view carries no host, region,
/// service or other Root-side field of theirs.
#[test]
fn the_seed_s_bedrock_view_is_this_root_s_view() {
    let ch = charter(PROVIDERS);
    let cat = crate::catalog::embedded();
    let owner = super::owner_prices(&ch, &cat);
    let v = crate::catalog::view(&crate::catalog::Active { cat, source: "embedded" }, &owner, &[]);
    let ours = |x: &Value, k: &str| x[k].as_str().is_some_and(|p| p == "bedrock-mantle" || p == "bedrock");
    let pick = |k: &str, by: &str| Value::Array(v[k].as_array().unwrap().iter().filter(|x| ours(x, by)).cloned().collect());
    let out = json!({"catalog_version": v["catalog_version"], "models": pick("models", "provider"), "providers": pick("providers", "id"), "source": v["source"], "v": 1});
    let text = format!("{}\n", icj(&out).unwrap());
    for leak in ["api.aws", "amazonaws", "sigv4", "region", "\"host\"", "us-east-1"] {
        assert!(!text.contains(leak), "the view carries {leak:?}");
    }
    assert_eq!((out["providers"].as_array().unwrap().len(), out["models"].as_array().unwrap().len()), (2, 6));
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../seed/src/provider/testdata/catalog/view-bedrock.json");
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&path, &text).unwrap();
    }
    assert!(std::fs::read_to_string(&path).unwrap_or_default() == text, "{} is not this Root's view: regenerate it with UPDATE_GOLDEN=1", path.display());
}
