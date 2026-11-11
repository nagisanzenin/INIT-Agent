# The model catalog (Root): file, rules, prices, update and the published view

```
Status: v1 · 2026-11-02 · Area: root (providers v2 PV-01, lane CAT of v0.6.0-preview)
Depends on: providers-v2.md §3.2 (the design), root/root.md, root/egress.md, release-signing.md
Defines:    the published view INIT_HOME/root/catalog.json (a contract for the body, PV-10, and the kernel, PV-09);
            ROOT_HOME/catalog/; the `catalog` lineage record; `init-root catalog …`; owner.sock `catalog.status`
            and `catalog.apply`
```

The Root meters with a catalog of providers, models and prices that it owns. The agent can read a copy of it and can
never change what the Root charges. The design is providers-v2.md §3.2; this page is what the code does, and where
the code differs from the design it says so (build/status/lanes-060/CAT.md lists the differences).

## 1. Files

| Path | Writer | Zone access | Content |
|---|---|---|---|
| `root/catalog/models.toml` (repo) | maintainer (PV-02, PV-03) | — | the catalog source, built into `init-root` (`include_str!`) |
| release assets `catalog-<version>.toml`, `catalog-<version>.toml.sig` | the maintainer | — | the same file and its signature (§4) |
| `ROOT_HOME/catalog/active.toml` (0600) | `init-root catalog update` | none | the owner-applied catalog |
| `ROOT_HOME/catalog/prev/<version>.toml` (0600) | the same | none | the last 5 replaced catalogs, for `--rollback` |
| `INIT_HOME/root/catalog.json` (0644) | the Root | read-only | the published view (§5) |

**Which catalog is active.** The newer, by `version`, of the built-in catalog and a valid `active.toml`. An upgrade of
INIT therefore brings its newer catalog even when an older one was applied by hand, and a catalog older than the one
built into the running Root is never active. An `active.toml` that does not pass the rules is ignored, the built-in
catalog is used and the Root raises the alert `catalog_invalid`.

## 2. The file and its rules

The schema is providers-v2.md §3.2.2 and §4.1; the rules CAT-1…16 are its §3.2.3. `init-root catalog check <file>`
runs them and prints every finding with its key path (a TOML syntax or unknown-key error is reported with its line).
Money strings compile to integer µUSD per million tokens, factors to parts per million, dates to day numbers.

v0.6.0 (PV-15a): a provider whose `auth` lists `aws_sigv4` names the AWS service it is signed for in `sigv4_service`
(1–32 of `a-z 0-9 -`; CAT-13: required with `aws_sigv4`, refused without it). The registry passes it to the signer
with the charter's `region` param (root/egress.md §3.2); the view never carries it. The built-in catalog's two such
providers are Amazon Bedrock's: `bedrock-mantle` (`bedrock-mantle.{region}.api.aws`, Claude's Messages API, service
`bedrock-mantle`) and `bedrock` (`bedrock-runtime.{region}.amazonaws.com`, OpenAI's models on the Responses API,
service `bedrock`). Their model rows ship `enabled = false` (no official Bedrock price was read) and a charter price
enables them.

## 3. Prices

`catalog/price.rs` resolves a row's price for one request (providers-v2.md §3.2.4): the dated change in force (an
increase from the date's first instant on Earth, UTC+14, a decrease from its last, UTC−12, so a request inside the
26 hours between them pays the higher of the two), the promotion end (`valid_until`, after 23:59:59 at UTC+14 the
row is unpriced), the window (the schedule's dearest window, or its cheap one only under the conservative rule), the
long-context tier (the provider-reported prompt total, every class repriced), the factor (modifiers, endpoint,
gateway fee; each step rounded up to whole ppm) and the cost (each class price rounded up, the sum rounded up once).
The reservation uses the dearest window, the dearest change within the next hour, the tier implied by one token per
request byte and the dearest input-side class.

**Unpriced means refused.** A billed request whose model has no price, whose row is disabled or past its promotion,
or which sets a modifier the row does not price, is refused `403 class.unpriced` before anything is forwarded. It is
not a demoting hit.

**Charter schema 1 (every install up to 0.5.6).** The charter's `[actions.providers.models."<model>"]` prices are
owner prices: they replace the catalog row's price blocks for that model on every provider of the class (the row's
multipliers stay, so a priced service tier is still recognised). The Root reserves and bills exactly what it billed
before, to the µUSD (v0.6.0's settlement is checked against v0.5.6's code on 12,000 usages of each of today's six
models). **An entry with no price key at all** (`min_level`, and `reserve_output_tokens` if wanted) is priced by its
catalog row `<provider>/<model>` instead: the long-context tiers, the cache writes by TTL (12 hours included), the
dated changes and the schedule's cheap window apply. A request for such a model with no enabled row is refused
`class.unpriced`.

**Settlement (v0.6.0, PV-04).** At the end of a request the Root splits the provider's usage into the classes (uncached
input, cache reads, writes of 5 minutes, 30 minutes, 1 hour and 12 hours, output), resolves the price over the request's
interval (the cheap window needs a trusted clock: the newest upstream `Date` header at most 6 h old with at most 60 s of
skew, and no jump of the wall clock against the monotonic one since; only a remote host's `Date` counts, since a loopback
or local server's comes from this machine's own clock, review §4.3 S4) and charges each class. A usage class the price
has no entry for is booked at the price's dearest class, at most the reservation (`price_drift`). A gateway's own cost
(OpenRouter `usage.cost`) more than 2 % above the Root's raises the settlement to it (`reported_above`); more than 2 %
below, the Root's stands (`reported_below`); both raise the alert `price_drift`. A row a response reports an unlisted
modifier for (an upstream that served a dearer service tier than the row lists) is billed at the dearest factor the
Root knows: the row's, any catalog row's, and at least 2× (review §4.3 S3: before, the row's own largest, ×1.0 on a row
that lists only `flex`), flagged `unpriced_modifier`, with the alert `price_drift`. Gemini usage of a modality a row's
text price does not cover (audio, in `promptTokensDetails` and the other breakdowns; any but text on the output side) is
a class without a price (S5). A request that asks for 12-hour writes and is answered with no TTL breakdown books its
writes at the dearer of the 30-minute and 12-hour prices (S6), and a row that prices 12-hour writes must price them in
every block, or the catalog check refuses it (CAT-4, N3). Plan and local rows cost 0. The `end` record
gains `billing`, `catalog_version`, `window`, `window_reason`, `tier`, `factor_ppm`, and `floored`, `reported_musd`
with `own_musd` when they apply.

**Price decreases need the owner (§3.2.6, Q1).** For each catalog row it meters, the Root keeps the price it last
metered each window, tier and class with (`ROOT_HOME/catalog/floors.json`). A lower catalog price, from an update, an
upgrade of INIT or a dated change reaching its date, is metered at that floor (`floored`) until the owner approves the
row for the catalog version in force: `init-root catalog approve <provider>/<model>…` or `--all`, or at `catalog update`
(the question after the diff, or `--approve-decreases`). An approval covers that version's later dated decreases too.
An increase applies at once. `catalog status` lists the decreases waiting (`pending_decreases`), and the alert
`price_decrease_pending` says so daily. A charter tariff has no floor: it is the owner's price.

## 4. Signed update

```
init-root catalog status [--json]                    version, source (embedded|active), verified_through, expiring and stale rows
init-root catalog check <file>                       the rules, offline
init-root catalog diff <file>                        rows added or removed, every price change with its % delta
init-root catalog update --from <dir> [--yes] [--allow-downgrade]
init-root catalog update --rollback [--yes]          the newest prev/<version>.toml, else the built-in catalog
init-root catalog approve <provider>/<model>… | --all approve price decreases the floors keep (§3)
```

- `<dir>` holds `catalog-<version>.toml` and `catalog-<version>.toml.sig`, the two files the owner downloaded; the
  newest version there with a signature is used, and its `version` must be the one in its name.
- The signature is an OpenSSH SSHSIG of the file under the namespace `init-catalog`, made with the release key
  (release-signing.md §4): `ssh-keygen -Y sign -n init-catalog -f <release key> catalog-<version>.toml`, which
  `scripts/sign-release.sh catalog --key <key> <dir>` runs before `sums` (it copies the release tag's
  root/catalog/models.toml in under its version, the copy the release's Root embeds, never the working tree's; `sums`
  and `check` verify the signature with the keys get.sh pins, and `check` compares the file with the tag's). The Root
  verifies it with the keys it pins (`init-root release keys`); the namespace keeps a release signature from passing
  as a catalog signature and the other way round.
- The update must be newer than the active catalog (`--allow-downgrade` lifts this, never below the built-in one),
  passes the rules, shows the diff and asks `apply? [y/N]` (`--yes` when not on a terminal). The running Root checks
  the rules, the signature and the version again, keeps the replaced file in `prev/`, writes `active.toml`, appends
  the lineage record `catalog{version, from, sha256, source, added, removed, repriced}` (`source`: `update` or
  `rollback`; the last three are counts), reloads the egress and rewrites the view. A request already admitted keeps
  the price it was admitted with.
- The Root never fetches a catalog; nothing in the agent zone can start an update.

owner.sock: `catalog.status{}` → the status object (with `pending_decreases`); `catalog.apply{toml, sig,
allow_downgrade?, approve_decreases?}` and `catalog.apply{rollback: true}` → `{version, from, sha256, source, added,
removed, repriced}`; `catalog.approve{rows}` or `{all: true}` → `{approved, version}` and a `catalog_approve` record;
refusals `catalog.invalid`, `catalog.signature`, `catalog.downgrade`, `catalog.none`.

## 5. The published view: `INIT_HOME/root/catalog.json`

**Contract (v1).** One ICJ line (sorted keys, no spaces) and a newline, mode 0644, written by the Root at start, on
every charter apply and after every catalog update or rollback, and only when its content changes. It is a pure
function of the active catalog, the charter's owner prices and its `accept_unverified` list: no clock-dependent
field, so a reader computes "now" itself from the schedules. Additions keep `v: 1`; a removal or a change of meaning
raises `v`. It carries no host, base path, endpoint parameter, OAuth setting, key or account data. Readers: the body
(`ModelInfo`, PV-10), the kernel (routes and measurement prices, PV-09), nothing else; the Root never reads it back.

Top level:

| Key | Type | Meaning |
|---|---|---|
| `v` | 1 | format version |
| `catalog_version` | string | `YYYY.MM.DD.n` |
| `source` | `embedded` \| `active` | where the active catalog came from |
| `sha256` | hex | of the catalog file |
| `verified_through` | date | the file's own claim |
| `providers` | array, by `id` | §5.1 |
| `models` | array, by `key` | §5.2 |
| `schedules` | object, name → schedule | as in the file: `tz`, `default`, `windows[{days, from, to, use}]`, `holiday_window`, `dearest`, `cheap`, `margin_s`, `doubt_calendar` (absent ones are null) |
| `calendars` | object, name → calendar | `tz`, `known_through`, `dates`, `workdays` |
| `server_kinds` | array, by `id` | `id`, `default_port`, `dialect`, `apis` (LOCAL templates; the probes are Root-only) |

### 5.1 Providers

v0.6.0 (lane EGR, PV-16): the charter's own providers (`kind = "custom"` and `"local"`) follow the catalog's in
`providers` and `models`, in the same shapes with `"source": "charter"`: their zone-facing routes, and per model
`context`, `max_out`, `apis`, `billing` (`"local"` or `"tokens"`), `confidence: "owner"` and, for a custom model,
its owner price. No endpoint, base URL or key.


`{"default_model", "dialect", "display", "id", "key_hint", "kind", "routes"}` (no host, base path, param, OAuth
setting or `sigv4_service`). `routes` are the zone-facing routes,
each `{"api", "balance", "dialect", "meter", "method", "path", "query"}` (`api`, `dialect` and `query` null when
absent; `dialect` null means the provider's). A route's `path` is what follows `/<provider id>/` on the egress wire.

### 5.2 Models

Identity and state: `key` (`<provider>/<model>`), `provider`, `model`, `served_as`, `display`, `dialect` (the
model's own dialect, or null for the provider's), `status`, `enabled` (false: a row the catalog disables, or a `3p`
row or one with no verified date that the charter does not accept), `why_not` (null, the catalog's `why_disabled`, or
`"unverified"`), `confidence`, `wire_verified`, `verified_date`.

Capabilities, exactly the catalog's keys (providers-v2.md §3.2.2): `context`, `ctx_known`, `max_out`,
`default_max_tokens`, `apis`, `tools`, `forced_tool_choice`, `parallel_tools`, `images`, `reasoning`, `replay`,
`edit_rule`, `effort`, `default_effort`, `caching`, `min_cache_tokens`, `tier`, `billing`, `shadow_price`, `gateway`, and
(v0.6.0) `reasoning_context`: `auto`, `current_turn` or `all_turns`, the `reasoning.context` a Responses request sends
for the model, or null for none (lane BODY).

**`effort`** maps each reasoning-effort level the model allows (`low`, `medium`, `high`, `xhigh`, `max`) to the value
sent on the wire, or `false` when the level is allowed but nothing is sent; a level that is not a key is not offered.
`default_effort` is one of its keys, or null for a model without reasoning effort. The `/model` effort column offers
exactly these keys. v0.6.0: in the view (and every Root reader) the six models v0.5.6 shipped carry v0.5.6's default
instead of the row's, so an upgrade does not change how an install runs with no `effort` line: high for
deepseek/deepseek-flash, deepseek/deepseek-v4-pro, anthropic/claude-opus-5-5 and anthropic/claude-sonnet-5-5, medium for
openai/gpt-6.1-sol and openai/gpt-6-astra (src/catalog `INIT_DEFAULT_EFFORT`, one list; a level the row's map drops
leaves the row's own default). The file's `default_effort` stays the vendor's (medium for claude-opus-5-5).

**`price`** is null for `billing = "plan"` and `"local"` rows (they cost nothing; `shadow_price` names the row whose
list price measures them). Otherwise, all prices in integer µUSD per million tokens:

| Key | Meaning |
|---|---|
| `priced_by` | `catalog`, or `owner` (the charter prices the model; only the effect is shown) |
| `schedule` | the schedule's name, or null (one window, `standard`) |
| `windows` | window name → prices `{"cache_write_12h", "cache_write_1h", "cache_write_30m", "cache_write_5m", "cached_input", "input", "output"}`; a class the provider does not price separately carries the input price |
| `tiers` | `[{"above_prompt_tokens", "measure", "windows"}]`, increasing; a request whose prompt total (`measure = "total_prompt"`: uncached + cache reads + cache writes; `"uncached"`: uncached only) is strictly above the threshold is billed entirely at that tier |
| `changes` | `[{"effective", "tiers", "windows"}]`, dated replacements of `windows` and `tiers` (`effective` a date; §3 for the instant) |
| `multipliers` | `"<field>:<value>"` → factor in ppm, or null for a value the Root refuses (`default`, `auto`, `standard`, `global` are ×1 and never listed) |
| `fee_ppm` | the provider's account fee as a factor (1000000 = none) |
| `valid_until` | the promotion's last day, or null |

Example (the PV-01 seed catalog, abridged to one model and two routes, with no charter price for the model):

```json
{"calendars":{"cn-public-holidays":{"dates":[],"known_through":"","tz":"+08:00","workdays":[]}},
"catalog_version":"2026.11.02.0","models":[{"apis":["chat_completions","messages","responses"],"billing":"tokens",
"caching":"automatic","confidence":"official","context":1000000,"ctx_known":true,"default_effort":"high",
"default_max_tokens":65536,"dialect":null,"display":null,"edit_rule":"free","effort":{"high":"high","low":"low","max":"max",
"medium":"high","xhigh":"high"},"enabled":true,"forced_tool_choice":false,"gateway":null,"images":true,
"key":"deepseek/deepseek-flash","max_out":393216,"min_cache_tokens":0,"model":"deepseek-flash",
"parallel_tools":true,"price":{"changes":[],"fee_ppm":1000000,"multipliers":{},"priced_by":"catalog",
"schedule":"deepseek","tiers":[],"valid_until":null,"windows":{"offpeak":{"cache_write_12h":150000,
"cache_write_1h":150000,"cache_write_30m":150000,"cache_write_5m":150000,"cached_input":3000,"input":150000,
"output":600000},"peak":{"cache_write_12h":300000,"cache_write_1h":300000,"cache_write_30m":300000,
"cache_write_5m":300000,"cached_input":6000,"input":300000,"output":1200000}}},"provider":"deepseek","reasoning":"default_on","replay":"mandatory_with_tools",
"served_as":null,"shadow_price":null,"status":"current","tier":"cheap","tools":true,"verified_date":"2026-10-20",
"why_not":null,"wire_verified":"live"}],"providers":[{"default_model":"deepseek-flash","dialect":"deepseek",
"display":"DeepSeek","id":"deepseek","key_hint":"sk-","kind":"api","routes":[{"api":"chat_completions",
"balance":false,"dialect":null,"meter":"billed","method":"POST","path":"chat/completions","query":null},
{"api":null,"balance":false,"dialect":null,"meter":"free","method":"GET","path":"models","query":null}]}],
"schedules":{"deepseek":{"cheap":"offpeak","dearest":"peak","default":"offpeak","doubt_calendar":"cn-public-holidays",
"holiday_window":"offpeak","margin_s":900,"tz":"+00:00","windows":[{"days":"mon-fri","from":"01:00","to":"04:00",
"use":"peak"},{"days":"mon-fri","from":"06:00","to":"10:00","use":"peak"}]}},"server_kinds":[],
"sha256":"…","source":"embedded","v":1,"verified_through":"2026-10-20"}
```

With a schema-1 charter that prices `deepseek-flash` (the template does), that model's `price` is instead
`{"priced_by":"owner","schedule":null,"windows":{"standard":{…300000, 6000, 1200000…}}, …}`: the Root bills the
charter's peak price around the clock, as before.
