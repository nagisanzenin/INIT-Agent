# Reconciliation: providers v2 (design → v0.6.0 code)

Status: PV-00 · 2026-11-03 · Area: root, body, kernel, tui (lane DOCS of v0.6.0-preview)

The ledger providers-v2.md §9 asks for ("Cross-doc … to settle in `reconciliation/providers-v2.md` through PV-00").
It records, for each part of docs/providers-v2.md (draft v0.1, 2026-10-20), what v0.6.0's code does where it departs
from the design, which owner doc now holds the contract, and what is open. Sources: the code on main at 0fd9e8d8 and
each lane's record in build/status/lanes-060/ (named per row). Where a record and the design differ, the code and the
record win (the v0.6.0 lane rules). A row marked **UNVERIFIED** could not be checked against the code or a record.

Decisions: **D** done as designed (listed only where a reader would doubt it), **C** changed (the owner doc says what
the code does), **N** not built in v0.6.0, **O** open (a follow-up named in the last column).

## 1. The catalog and meter v2 (§3.2; PV-01, PV-02, PV-03, PV-04)

| id | design § | built as | decision | owner doc now | source | follow-up |
|---|---|---|---|---|---|---|
| PV2-01 | §3.2.6 signature | an OpenSSH SSHSIG of `catalog-<version>.toml`, namespace `init-catalog`, release key 1 (the keys `init-root release keys` lists), not a raw Ed25519 with `CATALOG_PUBKEYS` and `~/.config/init-agent/catalog-signing.ed25519` | C | root/catalog.md §4; release-signing.md §9 | CAT.md deviation 1; PLAN-060 Decisions | the release protocol signs each catalog (sign-release.sh `catalog`) |
| PV2-02 | §3.2.2 schema | additions: `enabled = false` + `why_disabled`; cache-write TTL `"12h"` (`w720`); per-model `dialect`; `reasoning_context`; `changes[].tiers`; `geo` and `account_fee_permille` at the provider or under `price`; required and optional keys as CAT.md lists | C | root/catalog.md §2 | CAT.md deviations 2–20 | — |
| PV2-03 | §3.2.3 CAT-10 | a billed route whose api has no usage parser loads with a **warning** and its requests are refused `class.unpriced` (an error in the design); CAT-6 is checked in every price class | C | root/catalog.md §2 | CAT.md deviations 7, 8 | the warning goes when Interactions and Converse are parsed |
| PV2-04 | §3.2.7 view | no "price now" field: readers compute the window from `schedules` and `calendars` | C | root/catalog.md §5 | CAT.md "For BODY and KT" item 6 | — |
| PV2-05 | §3.2.6, Q1 | floors (`ROOT_HOME/catalog/floors.json`) and `catalog approve <row>… \| --all`, `catalog update --approve-decreases`; alert `price_decrease_pending` | D | root/catalog.md §4; root/egress.md §3.4 | CAT.md stage 2 | — |
| PV2-06 | §3.9 S1 | a charter tariff (every v0.5.6 charter prices its models) holds and bills exactly as v0.5.6: checked on 12,000 usages per preset model and 1,000 per random tariff; the catalog prices only an entry with no price key | D | root/egress.md §3.4 | CAT.md stage 2 | existing installs keep DeepSeek at peak until their charter drops its prices |
| PV2-07 | §3.2.4 window | `meter.window` defaults to `"conservative"` (rule C21); the Root trusts its clock from upstream `Date` headers (at most 6 h old, 60 s skew) | D | root/egress.md §3.4; root/root.md §3.12 | CAT.md stage 2; code charter.rs `MeterCfg` | — |
| PV2-08 | §3.2.8 seed | 123 rows, 20 providers, 113 enabled; Kimi's "$" read as USD from Kimi's own pages, so its rows are official, not `3p`; the CN calendar from the State Council notice, known through 2026-12-31 | C | root/catalog.md; D.md | D.md | PV-03 re-runs within 7 days of the tag (the 2027 notice; gpt-5.6-sol's promotion) |
| PV2-09 | §3.2.8 | not seeded: Vertex and Bedrock prices, Azure OpenAI deployments, the `minimax-plan`, `cerebras-code` and `ollama-cloud` plan routes | N | release notes, Known limits | D.md "Left" | — |
| PV2-10 | §3.2.2 limits | Claude Opus and Sonnet 5.5 `max_out` 128,000 (the vendor's documented maximum), not 131,072; kernel configs `providers add` wrote before keep 131,072 | C | root/catalog.md | D.md; CAT.md round log, "For the coordinator" item 7 | — |
| PV2-11 | §3.4.7, CAT-12/16 | the ToS denylist is lane D's re-read (`catalog::DENY`), reused for custom providers; Codex-client reuse and `agy` under a consumer login PROHIBITED | C | root/catalog.md; root/egress.md §3.5a | CAT.md deviation 19; D-verdicts.md | PV-20 note 2: a trailing dot in a custom host, and the `api.anthropic.com` OAuth row (lane SECFIX) |

## 2. Codecs and dialects (§3.3; PV-10…PV-15, PV-18)

| id | design § | built as | decision | owner doc now | source | follow-up |
|---|---|---|---|---|---|---|
| PV2-20 | §3.3.2 `Api` | a variant is added with its codec (`GeminiGenerate` in PV-13); an unknown api string is "another api" everywhere | C | body/provider.md §3.3 | BODY.md gap map | — |
| PV2-21 | §3.3.1 `ModelInfo` | `&'static` with interned strings, one per process (not `Arc`); no `forced_tool_choice`, `parallel_tools`, `ctx_known`, `billing` (nothing reads them); the carrier is a property of the dialect | C | body/provider.md §3.3 | BODY.md §2 "Differences" | a consumer that needs a field adds it in `catalog.rs` |
| PV2-22 | §3.7 safe mode | `routable` is checked only when `ceilings.json` lists the model; a body in safe mode on a `min_level > 0` model exits 78 (accepted by the coordinator) | C | body/provider.md §3.3 | BODY.md §2, §6 | — |
| PV2-23 | §3.3.6 | 21 Chat rows; `deepseek-host` split into `deepseek-host` (Fireworks, DeepInfra) and `deepseek-together`; Mistral sends no `stream_options`; GLM sends no `include_usage`; local rows replay nothing; Kimi's `prompt_cache_key` not sent; OpenRouter's Anthropic `cache_control` not built; a model descriptor has no `dialect` option | C | body/provider.md §3.8.4 | DIA.md stage 2 "Decisions" | Kimi's cache key needs its own render rule |
| PV2-24 | §3.3.3–3.3.4 | host rows `bedrock-mantle` (no binding beta), `vertex` (model in the URL, version in the body, beta kept), `foundry` (beta kept), `azure`, `bedrock-openai` (streams; no `prompt_cache_key`), `xai`, `siwc`; `anthropic-compat` sends notes as user text | C | body/provider.md §3.3 | BODY.md §6.1; D-facts W-A-28/29/37 | — |
| PV2-25 | §3.3.5 Gemini | generateContent per lane D's facts (signature placement, current-turn rule, finish reasons, the skip value once); W-A-14 (keep thought steps across a Gemini switch) undecided, as it concerns Interactions | C | body/provider.md §3.3 | BODY.md §7 | decide W-A-14 with PV-14 |
| PV2-26 | §3.3.5, §3.5.3 | the Root reads Gemini's cap, `generationConfig.maxOutputTokens` (either spelling, in `generationConfig` or `generation_config`), with `candidateCount` absent or 1, and meters and forwards generateContent; until INT-C every billed Gemini request was refused `request.output_limit` | C | root/egress.md §3.5a and its policy table | FOLLOW.md item 2; INT-B.md "Not done"; PV20.md note 6 | whether `maxOutputTokens` bounds thinking tokens on generateContent (the hold; FOLLOW.md "Left", lane D's fetch) |
| PV2-27 | §3.3.12 | round-close on `closed_round` codecs, `round_closed` and `cause` on epoch events, `INIT_TEST_FORCE_EPOCH`; B3 (Anthropic's breakpoint after 15 appended positions) not built | C | body/log-context.md §3.10, §4.2; body/boot.md | BODY.md §6.2, §6.4 | — |
| PV2-28 | §3.3.3 OpenAI | gpt-6.1-sol sends `reasoning.context: "all_turns"` (W-A-18), a stated golden change; `siwc` does not | C | body/provider.md §3.3 | BODY.md §6.4 | the OpenAI re-qualification (owner's go and a cap) |
| PV2-29 | PV-14, PV-15a, PV-15b | not built: Interactions (body and Root parser), Converse. PV-15a built: two catalog providers (`bedrock-mantle`, `bedrock` on bedrock-runtime) with the catalog field `sigv4_service`, rows disabled until the charter prices them; Mantle's OpenAI paths and Bedrock API keys not built | C | release notes, Known limits; provider-configuration.md | BODY.md; BEDROCK.md; CAT.md "Left after PV-04"; KT.md §3 difference 2 | v0.6.x or v1.1 (Q5) |
| PV2-30 | PV-18 | `Family` not extended (the golden test matches it exhaustively): `wire::Kind` names all five apis; `drop_block` on an open round with a dropped block answers 400 (undocumented upstream) | C | testing.md §3.4.9 | DIA.md stage 1 "Differences" | — |

## 3. Credentials and auth (§3.4; PV-06, PV-07, PV-08)

| id | design § | built as | decision | owner doc now | source | follow-up |
|---|---|---|---|---|---|---|
| PV2-40 | §3.4.2 keychain | Security.framework's file-keychain API in process (`dlopen`, under `sys/`), not `/usr/bin/security` (which stored a test item in the login keychain when the named keychain did not exist, and whose ACL trusts `security` itself) | C | root/egress.md §3.2 | AUTH.md §2.1 (incident 2026-11-02) | — |
| PV2-41 | §3.4.2 `auto` | `auto` = `file` in v0.6.0; the keychain is opt-in (`[keys] store = "keychain"`); an ad-hoc-signed Root is a new code identity at each upgrade, so macOS asks again per item | C | root/egress.md §3.2; provider-configuration.md | AUTH.md §2.1, §4b; PLAN-060 Decisions | the owner's Developer ID decision; KS-02r not run (Not verified) |
| PV2-42 | §3.4.2 backends | `secret-service` not built (no per-application ACL, so no better than a 0600 file; untestable here); `wincred` a doc note only | N | root/egress.md §3.2 | AUTH.md §2.1 | kernel/sandbox.md's S-L-KS and W-KS-1 rows wait for these backends |
| PV2-43 | §4.2 rule numbers | C19 `[keys] store`, C20 `[providers]`, C21 `[meter]`/`[catalog]`, C22 `command` (the design's C16–C18; C16–C19 were taken) | C | root/root.md §3.12 | EGR.md decision 3; AUTH.md §2.1; INT-B.md merge 6 | — |
| PV2-44 | §3.4.3 verification | a provider the charter does not list is `skipped`, not `keys.unknown_provider` (the first-run setup sends the key before `providers.add`) | C | root/egress.md §3.2 | AUTH.md §2.1 | — |
| PV2-45 | §3.4.3 line guard | a word may start after any character a key cannot contain (a superset of `(?:^|\s)`); also holds back a pasted `/auth/callback?…code=` line | C | root/root.md §4.2 | AUTH.md §2.1; SIWC.md §1 | PV-20 S5: the fields of structured credentials (lane SECFIX) |
| PV2-46 | §3.4.4 SIWC | host id `urn:uuid:` UUIDv4 (W-D-02), kept with the client id after logout; a 401 refreshes once and deletes the tokens only on a terminal refresh answer; a mid-stream `response.failed` is relayed; endpoints are compiled constants; logout turns consent off; no `flock` path with the daemon down; OA-08's hosted tool is `class.provider_tool` | C | root/root.md §3.18; guide.md | SIWC.md §2 | SIWC.md §6 items 2–5 |
| PV2-47 | §3.4.4, §3.4.7 terms | added beyond the design (OpenAI's terms of 2026-09-29): background consent typed at login (default no), the Root-recorded owner-turn window without consent, `requests_per_day`, and the kernel proxy's peer check for plan routes | C | root/root.md §3.18; kernel/proxy.md; guide.md | AUTH.md §5; SIWC.md §1; KT.md PV-09 | PV-20 B1: G0's candidate code can reach the Root's egress directly (lane SECFIX) |
| PV2-48 | §7 keychain in the zone | full access now denies `com.apple.SecurityServer` (trustd, trustd.agent, ocspd stay); user-added root CAs and client certificates in the login keychain are unavailable to TLS in the zone | C | root/root.md §3.3.2a; kernel/sandbox.md §8; adr/012 | AUTH.md §2.3 | — |
| PV2-49 | §3.4.5 SigV4 | `sign` signs `host;x-amz-content-sha256;x-amz-date` (+ token), and `content-type` when the request has one (PV-15a: both readings of the IAM guide; equal to curl's signature); the Bedrock `%3A` case checked against a second implementation only (**UNVERIFIED** against AWS; no PV-15a route has a model in its path) | C | root/egress.md §3.2 | AUTH.md §6.1; BEDROCK.md | — |
| PV2-50 | §3.4.5 `command` | C22 checks schema-1 providers only; no catalog provider lists `command` | O | root/root.md §3.12 | INT-B.md "Not done"; PV20.md note 3, S4 | lane SECFIX |

## 4. Egress classes v2 (§3.5; PV-05, PV-16)

| id | design § | built as | decision | owner doc now | source | follow-up |
|---|---|---|---|---|---|---|
| PV2-60 | §3.9 S2 | schema 1 is frozen (`registry::v1_routes`, v0.5.6's table verbatim), not re-derived from the catalog | C | root/egress.md §3.5a | EGR.md decision 1 | — |
| PV2-61 | §4.2 | `[providers.<id>]` is accepted in schema 1 too; schema 2 drops the built-in DeepSeek row | C | root/egress.md §3.5a; provider-configuration.md | EGR.md decision 2 | — |
| PV2-62 | §3.5.2 misses | a registry route miss is `class.path` (`class.method` when only the method differs), not `class.unmetered`; a POST forwards exactly its fixed query or none | C | root/egress.md §3.5a | EGR.md decisions 4, 5 | — |
| PV2-63 | §3.5.3 | `n`, `best_of`, `candidateCount` stay `request.output_limit`; policy rows apply to schema 1 too (except the dialect-dependent ones); remote media means any non-`data:` URL inside the conversation keys; strict JSON (no duplicate keys) | C | root/egress.md §3.5a | EGR.md decisions 6, 9, 11, 12 | PV-20 S1: case-variant keys (lane SECFIX) |
| PV2-64 | §3.5.4 OpenRouter | `transforms` is gone upstream: `plugins` may hold only `{"id": "context-compression", "enabled": false}` | C | root/egress.md §3.5a | EGR.md decision 8; D-facts W-B-40 | — |
| PV2-65 | §3.5.5 LOCAL | in full access (the default) the agent reaches loopback directly, so the design's "the agent sandbox still denies loopback" holds only in workspace mode and for members and probes; `local add` refuses an exposed server; a smaller reported context refuses the registration; Ollama's derived model after the owner's yes; the Root's conformance probe is one case | C | root/egress.md §3.5a; provider-configuration.md | EGR.md decisions 13–16 | PV-20 S2, S3 (lane SECFIX) |
| PV2-66 | §4.2 provider limits | `requests_per_day`, `bytes_per_day`, `rate_per_min` inside `[providers.<id>]` are refused (C20), not enforced; the plan's `requests_per_day` is the exception | C | root/egress.md §3.5a | EGR.md "Left"; INT-B.md merge 6 | per-provider counters rebuilt from the ledger |
| PV2-67 | §3.9 S2 | the charter template stays schema 1; `charter check` prints no schema-2 equivalent | N | provider-configuration.md | EGR.md "Left" | — |
| PV2-68 | §4.6 | `x-egress-billing` and `x-egress-catalog` response headers not built (no match in the Root's code) | N | — | code search at 0fd9e8d8 | — |
| PV2-69 | §3.5.7 | EGR's interim `ceiling` still computes catalog-priced gates' prices, which reserve and settle nothing (meter v2's `Priced` does); a gateway's `cap` still comes from it | O | — | INT-B.md "Not done" | a cleanup with no behaviour change |

## 5. Kernel, TUI and effort (§3.6, §3.7, §4.8; PV-09, PV-17)

| id | design § | built as | decision | owner doc now | source | follow-up |
|---|---|---|---|---|---|---|
| PV2-80 | §4.8 | a config route outside the view is dropped with an alert, not a config error; config schema 3 is not introduced (nothing reads the version) | C | kernel/config.md §4.5; kernel/proxy.md §3.5 | KT.md §3 difference 1, gap map | — |
| PV2-81 | §3.6 families | `converse` is not a kernel family; `%3A` decoded in upper case only (stricter than the Root) | C | kernel/proxy.md §3.5 | KT.md §3 differences 2, 4 | — |
| PV2-82 | §3.7 `model` event | the kernel checks `INIT_HOME/root/model.json` once a second; the Root sends no `model` event | C | kernel/proxy.md; kernel/supervise.md | KT.md §3 difference 3 | — |
| PV2-83 | §3.7 probes | a probe's view is a copy at `state/kernel/catalog.json`, not under the probe root's `root/` | C | kernel/supervise.md | KT.md §3 difference 5 | — |
| PV2-84 | §4.4 `providers.list` | keeps its v0.5 shape plus `models_list: true`; the v2 per-model data is `models.list`; readiness of `openai-chatgpt` not wired | C | root/root.md §4.2; tui.md §3.8 | KT.md §3 difference 6; SIWC.md §6 item 4 | the onboarding lane |
| PV2-85 | §4.4 | `keys.list` and `keys.delete` are not owner.sock requests (the CLI has `keys check` and `keys delete`); `model.probe_failed` not built | N | root/root.md §4.2–§4.3 | code search at 0fd9e8d8; KT.md PV-17 (the refusal list) | — |
| PV2-86 | §3.7 effort | the effort levels are the catalog row's (`catalog::effort_levels`, one reader); `INIT_DEFAULT_EFFORT` keeps the six v0.5.6 presets at v0.5.6's default (the catalog's `default_effort` is the vendor's); a hand-edited `effort` line never stops the Root | C | provider-configuration.md "Reasoning effort"; kernel/config.md §4.1 | U.md rounds 2–4 | — |
| PV2-87 | §3.7 | **UNVERIFIED** (seen, not tested): a `model.json` with no effort (a model with no effort levels) keeps the configured `[model]` effort, which belongs to another model | O | release notes, Known limits | INT-B.md "Not done" | lanes KT and U |
| PV2-88 | §3.6 gate | the gate's request view picks the head object's family by provider name (harmless while no Gemini default can pass G3) | O | — | KT.md §2b item 4 | with a Gemini default |

## 6. Open questions (§9)

| Q | Answer in v0.6.0 | Source |
|---|---|---|
| Q1 | the recommended one: approval per (row, change), `catalog approve` for what stays pending | CAT.md stage 2 |
| Q2 | the recommended one: the TUI carries a key once in `keys.set` (tui.md T-2 amended) | AUTH.md §2.1, §4 |
| Q3 | the recommended one: no owner override of a GRAY verdict | D-verdicts.md; CAT.md deviation 19 |
| Q4 | **the owner accepted it** (3 Nov 20:0x): in process; +5,851 Root lines in v0.6.0 (23,031 → 28,882 at INT-B, all lanes), per-module counts in root/root.md §4.8; a "Root diet" pass after v0.6 | PLAN-060; INT-B.md "Size" |
| Q5 | the recommended one: generateContent first; Interactions (PV-14) not built in v0.6.0; Converse in v1.1 | BODY.md §7; KT.md §3 |

## 7. The cross-doc list of §9

| Doc | State | Source |
|---|---|---|
| root/egress.md | §3.2 (the store, kinds, the line guard), §3.4 (meter v2), §3.5a (registry, LOCAL, policy), §3.6, §4.2 | AUTH.md §4; CAT.md; EGR.md |
| root/root.md | C19–C22, the files, the owner.sock requests and Root lines, the CLI rows, lineage kinds `catalog`, `catalog_approve`, `credential`, `model_select`, §3.18, §4.8's lines | AUTH.md §4; CAT.md; EGR.md; KT.md; SIWC.md §1 |
| kernel/proxy.md, kernel/config.md | §3.5, §3.10.1, §3.10.3, §4.2, §4.4, §4.7; config §4.5 | KT.md PV-09; L-gates2 §10.9 |
| body/provider.md, body/log-context.md | §3.1, §3.3, §3.8.4, §3.10; the epoch fields | BODY.md; DIA.md |
| tui.md | T-2 (one `keys.set` frame), `/model`, `/providers`, `/login`, `/logout`, the effort picker | AUTH.md §4; KT.md PV-17; U.md |
| kernel/sandbox.md | §8 keychain rows (CAL-3, S-K1–S-K4); S-L-KS and W-KS-1 wait for backends not built (PV2-42); the catalog-signing key file is not used (PV2-01) | AUTH.md §2.3 |
| testing.md | §3.4.7–§3.4.10 (mocks); §3.20 (the providers v2 test ids, PV-00) | DIA.md; this ledger |
| CONVENTIONS.md §4 | rows for the catalog, the credential store and auth kinds, dialects, the registry, the published views (PV-00) | — |
| CONVENTIONS.md §5 | **O**: the "Providers" and "Keys" lines still describe v0.5 (the §10 spec deltas below); for the coordinator | providers-v2.md §10 |
| the onboarding lane | not in v0.6.0: the first-run setup keeps v0.5's `providers.list` path | KT.md §3 difference 6 |

## 8. Spec deltas (§10)

| Delta | State |
|---|---|
| a Root-owned, signed catalog instead of a T0 price file | done (PV2-01, PV2-08) |
| `meter.window = "conservative"` instead of "keep the peak window" | done for catalog-priced models (PV2-07); a charter tariff still bills peak around the clock (PV2-06) |
| six wire APIs with dialects | four built (Chat Completions, Messages, Responses, Gemini generateContent in the body only: PV2-26); Interactions and Converse not built (PV2-29) |
| keychain where available, files as fallback | changed: files by default, keychain opt-in on macOS (PV2-41, PV2-42) |
| prices in the catalog; the charter selects and may override | done; existing charters keep their prices (PV2-06) |
| the complete formula of §3.2.4 | done (PV-04) |
| codec-aware history edits | done (PV2-27) |
| the LOCAL class | done, with the full-mode residual (PV2-65) |
| `/model` selects the L0 default | done |
| kernel routes from the view | done (PV2-80) |
| tui.md T-2: one key in transit | done (Q2) |
| body model table from the view, static table as fallback | done |
| root.md §4.8 budget + ≈ 3,200 | changed: +5,851 for all of v0.6.0, accepted (Q4) |
