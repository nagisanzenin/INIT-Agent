# Configure an API gateway or local model

> **Status: experimental (v0.2.0-preview).** Live-tested: DeepSeek through the installer
> (deepseek-flash, deepseek-v4-pro). OpenAI's gpt-6.1-sol on OpenAI's own host was qualified live
> on v0.5.2 (`scripts/qualify-provider.sh` PASS 7/7 on a v0.5.2 install, 2026-10-29:
> build/status/qualify/openai-gpt-6.1-sol-v0.5.2.json) and re-qualified on v0.5.4's bundle
> (2026-10-30: openai-gpt-6.1-sol-v0.5.4.json); v0.6.0 did not re-run it (no OpenAI key at release
> time), so the app marks it "experimental (not live-tested)" and `/model` "not live-tested". Every other
> configuration below
> (Chat-compatible gateways, OpenAI's gpt-6-astra, Responses or Messages at a gateway's URL,
> Anthropic, local no-auth servers) is implemented and covered by offline tests only. Set them
> up in the app (`init-agent`'s first run, `/setup`, `/model`, `/key`) or with
> `init-root providers add`; the app marks them "experimental (not live-tested)".

## In the app (v0.2.0-preview, UX-KEYMODEL)

You do not need to edit the two files below by hand. On the first `init-agent` without a usable key, the TUI asks
for the provider, then the key (hidden; it goes only to the Root, stored 0600), then the model, and starts the
chat. Later, `/model` switches models (and, v0.6.0, their reasoning effort), `/key` replaces a key and `/setup` runs the
setup again. From a shell:

```
init-root providers list                     # configured providers and models, and the catalog
init-root models [--provider P]
init-root providers add gateway --base-url https://gw.example/team/v1 --model custom-model --price 1.00,1.00,2.00
init-root keys set gateway                   # hidden input; never an argument; checked at $0 first (v0.6.0)
init-root model use gateway/custom-model     # rewrites [model] in kernel/config.toml; the kernel restarts
init-root model use deepseek/deepseek-flash --effort max   # v0.6.0: the reasoning effort too (see below)
init-root keys check                         # each key's state and where it is kept; never the key
```

`keys set` first checks the key with one free `GET …/models` to the provider; a key the provider rejects is not
stored (`--no-verify` skips the check). From v0.6.0 the charter's `[keys] store` chooses where new keys go: `"file"`
(0600 files in `ROOT_HOME/keys/providers/`, the default in v0.6.0, since `"auto"` means files) or `"keychain"` (the
macOS login keychain; after each INIT upgrade macOS asks you once per key to allow the new `init-root`, because its
releases are not yet signed with a fixed identity). `keys move --to keychain|file` moves the keys you have.

**Cloud providers (v0.6.0).** A provider table may name another auth kind: `auth = "aws_sigv4"` with
`region = "us-east-1"` and `service = "bedrock"` (store the access key with `keys set <id> --kind aws`; for Bedrock's
own routes use the catalog's `bedrock-mantle` and `bedrock` providers, below),
`auth = "google"` (`keys set <id> --kind google-sa --from-file sa.json`, or `--kind google-adc`),
`auth = "azure_entra"` (`--kind azure-client`), `api-key` or `goog-api-key` (a plain key). For a single sign-on tool,
`auth = "command"` with `command = { argv = ["/usr/local/bin/aws", "configure", "export-credentials", "--format", "process"],
format = "aws-credential-process" }`: the program must live outside your home folder and INIT's folders, and it and
every folder above it must be owned by root and not writable by a group or by everyone (AWS's own installer puts the
CLI there; Homebrew's `/opt/homebrew` is yours, so a program there is refused: with full access the agent is you and
could replace it). `charter check` says so if it does not, and the Root checks again before every run. Only DeepSeek is tested live; these kinds are tested against AWS's published
signing vectors and local stand-ins for the token endpoints.

`providers add` writes the same values as the fragments below: the charter's `[actions.providers]` (µUSD per
1M tokens) through the charter check and apply path, and the kernel's `[providers.<id>]` table (decimal USD per
1M tokens). Presets: `deepseek` (live-tested), `openai` (gpt-6.1-sol qualified live on v0.5.2 and v0.5.4, not re-run
on v0.6.0, so experimental; gpt-6-astra experimental), `gateway`, `anthropic`, `local` (experimental, not live-tested). `anthropic`
and `openai` with `--base-url` configure a Messages or Responses gateway, which is experimental: the live test was of
OpenAI's own host.

## Reasoning effort (v0.6.0)

Each catalog model runs at a reasoning effort. Higher effort makes the model spend more reasoning tokens before it
answers; every provider here bills reasoning tokens as output, so a higher effort costs more per turn (and a lower
one less), at the same prices. Choose it with `/model` in the app (after the model, a second picker offers that
model's values, the current one marked) or from a shell:

```
init-root models                                          # each model's prices and effort values, its default
init-root model use deepseek/deepseek-flash --effort max   # sets [model] effort; the kernel restarts
init-root model use deepseek/deepseek-flash --effort high  # the default: the effort line is removed
```

`model use` writes `effort = "<value>"` under `[model]` in `INIT_HOME/kernel/config.toml`. The kernel copies it into
each body's `boot.json`, and the body puts it on the wire (`reasoning_effort` for DeepSeek, `output_config.effort`
for Anthropic, `reasoning.effort` for OpenAI; docs/body/provider.md §3.6–§3.8). The model's default is written as no
`effort` line, which is what every install ran before v0.6.0, so a default-effort install keeps its file and its
request bytes. Without `--effort`, `model use` keeps an effort already set when the new model takes it, and otherwise
the new model runs at its default.

Only a value the model takes is accepted. The values are the model catalog's (root/catalog/models.toml, each model's
`effort` map and `default_effort`, lane D's verified values; `init-root catalog status` names the catalog in force),
read in one place (root `catalog::effort_levels`; the TUI gets them from `providers.list`). The default is what the
body runs with no `effort` line: it reads the same row from the Root's published view (`INIT_HOME/root/catalog.json`).
For the six models v0.5.6 shipped, INIT keeps v0.5.6's default whatever the vendor's (root `catalog::INIT_DEFAULT_EFFORT`,
the one list): with no line v0.5.6 ran DeepSeek, Opus and Sonnet 5.5 at high and the OpenAI models at medium, so an
upgrade does not change an install's quality, cost or requests. Other models take their row's `default_effort`. `model use` and the picker refuse any other value before anything is
written or sent. The Root checks the file's `[model] effort` again before it starts the kernel, so a hand edit cannot
reach a request, and it never stops the agent for one: an upgrade must not stop an install that ran the day before.
For a value the selected model does not take (`effort = "minimal"` on DeepSeek, any `effort` line on a gateway, local
or other custom model) the kernel runs the model's default instead (high for DeepSeek; no effort at all for a model
with no values, as with no line), sent to it in the `hello` answer's `model` block (docs/root/root.md §4.1.3). Your
line stays in the file. One `config_error` alert names the file, the line, what runs and the fix:

```
[root] /Users/you/.init/kernel/config.toml: the line effort = "minimal" is ignored: effort "minimal" is not one
deepseek/deepseek-flash takes; it takes low, medium, high, xhigh, max (default high). The kernel runs
deepseek/deepseek-flash at its default effort, high. To fix the line, run `~/.init-root/bin/init-root model use deepseek/deepseek-flash --effort high`
(or edit it)
```

It is not repeated when the kernel restarts on the same file. Until the line is fixed, `init-root status` prints
`effort: the line effort = "minimal" in … is ignored; the kernel runs high · to fix it: …`, and the TUI's `/status`
and `/root status` say the same (the Root's `status.effort`). `model use` with or without `--effort` rewrites the line
and restarts the kernel; after a hand fix, the next kernel start reads it. That check is enough because the kernel
reads the file only at its start, every kernel the Root runs is started at that one point, and the effort reaches the
wire only through it; an effort that is not a string, or a file that does not parse, is still the kernel's own exit 78.

The preset models, from the catalog (version 2026.11.03.1):

| Model | Levels (low to high) | Default | Sent on the wire |
|---|---|---|---|
| deepseek/deepseek-flash, deepseek/deepseek-v4-pro | low, medium, high, xhigh, max | high | `reasoning_effort` low, high, high, high, max: DeepSeek runs medium and xhigh as high, so they send what high sends |
| anthropic/claude-opus-5-5 | low, medium, high, xhigh, max | high (v0.5.6's; the vendor's is medium) | `output_config.effort`, the level itself |
| anthropic/claude-sonnet-5-5 | low, medium, high, xhigh, max | high | `output_config.effort`, the level itself |
| openai/gpt-6.1-sol, openai/gpt-6-astra | low, medium, high, xhigh, max | medium | `reasoning.effort`, the level itself |

Every other catalog model takes the levels its row lists (`init-root models`); a level a row maps to `false` is accepted
and sends no effort field. A gateway, local or other custom model has no effort values: `--effort` is refused for it,
selecting it drops an effort that was set, and it runs at the server's own default (a hand-written `effort` line for it
is ignored, as above). Before v0.6.0's catalog (round 1 of this release) a smaller table offered fewer levels and marked
Anthropic's other levels UNVERIFIED; lane D verified them (providers v2 PV-03, build/status/lanes-060/D-facts.md §2).

Implementation guide, 2026-10-23. These examples describe configurable wire compatibility;
they are not live certification of a vendor or model. Native isolation and the release A/B
qualification are tracked separately.

Two configurations must agree. The owner’s Root charter authorizes the destination,
endpoint, authentication and tariff. `INIT_HOME/kernel/config.toml` selects the model,
body adapter and proxy routes. A model descriptor alone grants no network access.
Use the exact same provider alias and model ID in both configurations. A model ID is
sent upstream unchanged; it must exist on that server.

## Chat-compatible gateway with a path prefix

Merge this fragment into the existing Root charter. The host and tariff below are
illustrative, not a real service or a current price. Replace them with your gateway
and its effective tariff before making requests. Root prices use **micro-USD per
million tokens**: `1000000` means USD 1 per million tokens.

```toml
[actions.providers]
destinations = ["gateway.example:443"]
methods = ["POST"]
paths = ["chat/completions"]

[actions.providers.providers.custom]
host = "gateway.example:443"
api = "chat"
base_path = "/team/v1"
auth = "bearer"

[actions.providers.models."custom-model"]
min_level = 0
input_musd_per_mtok = 1000000
cache_read_musd_per_mtok = 1000000
output_musd_per_mtok = 2000000
reserve_output_tokens = 4096
```

Merge this matching fragment into `INIT_HOME/kernel/config.toml`. Kernel proxy tariffs
use decimal **USD per million tokens**, so they use different units from the Root.
The limits here are examples; set the model’s actual context/output limits.

```toml
[model]
provider = "custom"
id = "custom-model"

[model.descriptor]
api = "chat_completions"
context_window = 131072
max_output = 32768
default_max_tokens = 4096
request_max_tokens = 4096
chat_stream_usage = true
native_extensions = false

[providers.custom]
preset = "deepseek"

[providers.custom.models."custom-model"]
context_window = 131072
max_output = 32768
reserve_output_tokens = 4096
prices.standard = { input = "1.00", cache_read = "1.00", output = "2.00" }
```

The body requests `/custom/chat/completions`; Root forwards to
`https://gateway.example/team/v1/chat/completions`. `preset="deepseek"` supplies the
canonical Chat route here; the custom alias does **not** enable DeepSeek thinking
fields. For the selected model, a descriptor also infers the matching preset when
`preset` is omitted. Explicit `preset="openai"` with a Chat descriptor adds the
canonical Chat route to the kernel allowlist; Root must still allow it independently.

Place the gateway credential in `ROOT_HOME/keys/providers/custom`, owned by the Root
owner with mode `0600` (or store it with `keys set custom`, which also checks it). It is a secret file, not a kernel
configuration value. Root
injects the authorization header and does not forward body-supplied credentials.
Do not put keys in the model descriptor or repository.

Changing `destinations` replaces that list. To retain existing providers, retain their
exact destinations, endpoint paths, provider tables and model tariff entries too.
These are fragments, not complete replacement charter/kernel files.

## Native Responses and Messages aliases

Use the same two fragments and substitute the following fields together. Both native
adapters emit `v1/` in the internal request path, unlike the Chat adapter.

| Setting | Responses gateway | Messages gateway |
|---|---|---|
| Root provider `api` | `"responses"` | `"messages"` |
| Root class `paths` | `["v1/responses"]` | `["v1/messages"]` |
| Root provider `base_path`, normal upstream | `""` | `""` |
| Root provider `base_path`, upstream `/team/v1/...` | `"/team"` | `"/team"` |
| Kernel descriptor `api` | `"responses"` | `"messages"` |
| Kernel provider `preset` | `"openai"` | `"anthropic"` |
| Typical Root `auth`, if required by that gateway | `"bearer"` | `"x-api-key"` |
| Body request | `/custom/v1/responses` | `/custom/v1/messages` |
| Output bound on the wire | `max_output_tokens` | `max_tokens` |

Choose authentication according to the actual gateway; the API dialect does not
imply a credential scheme. Set `base_path=""` for the normal native `/v1` upstream;
using `"/v1"` here would produce `/v1/v1/...`. Prefixes are joined literally.

These select the existing native adapters, including native streaming/tool-call
parsing and provider-bound replay. They do not translate native requests into Chat.
The configured alias remains the provider identity in generated conversation records
and Root request records.

Unknown custom models default to text/tool operation with `images=false`. Their
model-specific cache/thinking request extensions default off. Set
`native_extensions=true` only for an endpoint/model supporting the existing adapter’s
extensions: Responses reasoning/encrypted-content requests and explicit cache fields,
or Messages adaptive thinking, output effort, cache controls and thinking-binding beta.
It is an explicit capability choice, not automatic capability detection. Without it (the `anthropic-compat`
dialect, v0.6), harness notes such as the context signal go to a Messages gateway as user text after the tool
results, not as mid-conversation `system` messages, which only Claude's own API accepts. Known built-in
models retain their existing defaults; an explicit descriptor can override this flag.
The current descriptor does not expose a generic vision capability switch.

## Local Chat server without authentication

Starting from the Chat example, replace the Root destination and provider table with:

```toml
[actions.providers]
destinations = ["127.0.0.1:11434"]
methods = ["POST"]
paths = ["chat/completions"]

[actions.providers.providers.custom]
host = "127.0.0.1:11434"
api = "chat"
base_path = "/v1"
local = true
auth = "none"
```

Keep the matching model tariff table. For a server with no API charge, set all Root
and kernel tariff values to zero; token usage is still recorded. This excludes hardware,
electricity and hosting costs. Use the server’s exact loaded model ID in both files.
The forwarded URL is `http://127.0.0.1:11434/v1/chat/completions`. The local server
must run in the network environment visible to Root; a host outside Root’s container
is not automatically reachable as localhost.

No key file is read for this provider. Unauthenticated access requires explicit
`local=true`, an explicit API dialect and an exact `127.0.0.1:<port>` or
`localhost:<port>` destination. LAN addresses, IPv6 loopback and arbitrary unauthenticated
remote hosts are not covered by this configuration. This can use an Ollama-compatible
server’s **Chat-compatible endpoint**; it does not implement Ollama’s native API.

## Register a local model server (v0.6.0, `init-root local add`)

Since v0.6.0 the Root registers a model server on this computer itself, checks it, and writes the charter entry:

```sh
~/.init-root/bin/init-root local scan     # what answers on the usual ports (11434, 8080, 8000, 30000, 1234, 1337), read-only
~/.init-root/bin/init-root local add qwen --server ollama --endpoint 127.0.0.1:11434 \
    --model qwen3.6:35b-a3b --context 65536 [--max-out 16384] [--api chat_completions] [--key] [--yes]
~/.init-root/bin/init-root local remove qwen
~/.init-root/bin/init-root doctor         # re-checks that each registered server listens on loopback only
```

`--server` is one of `ollama`, `llama-server`, `vllm`, `sglang`, `lmstudio`, `mlx-lm`, `jan`, `localai`,
`openai-compatible`. `local add` does this, in the Root's own process (the agent never reaches the server's port):

1. **Endpoint.** Exactly `127.0.0.1:<port>` or `[::1]:<port>`: never a hostname, `localhost`, `0.0.0.0` or a LAN
   address. The Root talks plain HTTP to that literal and follows no redirect.
2. **Exposure check.** If the same port also answers on one of this computer's other addresses, the server listens on
   the LAN (anyone there can use its unauthenticated model-management endpoints): `local add` refuses
   (`local_exposed`) until the server is bound to loopback. `init-root doctor` repeats the check later.
3. **Fingerprint.** `GET v1/models` must answer the way the declared kind does (default ports are shared, so the kind
   is never guessed from the port), and must list `--model`.
4. **Context.** `--context` is required and at least 32,768 tokens (shorter contexts truncate tool loops silently).
   The Root compares it with what the server reports: llama-server's `n_ctx`, vLLM's `max_model_len`, Ollama's model
   parameters. A smaller reported context refuses the registration (`local_ctx_mismatch`). Ollama ignores context
   settings on its OpenAI path, so the Root asks to create a derived model with the context in it,
   `init-<model>-ctx64k` (`POST api/create` with `parameters.num_ctx`), and registers that one. Kinds that report no
   context are registered with the declared value (`ctx_known = false`).
5. **Tool-call probe** ($0, against your server): one request asking for two tool calls at once. A model that answers
   with tool calls in its text instead is registered with `tool_calling = "failed"` and is not selectable as the
   default; `--accept-probe-failure` overrides that. Lane DIA's full conformance set runs with
   `init-mockllm conformance --url http://127.0.0.1:<port> --api chat_completions:<kind> --model <id>`.
6. It shows the `[providers.<id>]` block it appends to `charter.toml` (your other text is not touched), asks, and
   applies the charter. The probe result is kept in `~/.init-root/local/<id>.json`.

```toml
[providers.qwen]   # added by local add
kind = "local"
server = "ollama"
endpoint = "127.0.0.1:11434"
api = "chat_completions"
auth = "none"
models = { "init-qwen3.6-35b-a3b-ctx64k" = { min_level = 0, context = 65536, max_out = 16384 } }
```

Only the kind's inference paths are forwarded: `POST v1/chat/completions` and `GET v1/models`, plus `v1/responses`
and `v1/messages` on Ollama, llama-server, vLLM and LM Studio. Everything else (Ollama's `api/pull`, `api/create`,
`api/delete`; llama-server's slots, tools and props; vLLM's and SGLang's admin endpoints) is refused `class.path`.
Local models cost no money; their tokens are counted and the class's volume and rate limits apply. Turn the server's
own tool or agent modes off (`llama-server --tools`, `VLLM_SERVER_DEV_MODE`, Jan's MCP): INIT never routes to them,
but other programs on this computer could. In full access mode (the default) the agent's own programs can reach
loopback ports directly, like the rest of your network; in workspace mode they cannot.

## Catalog providers in the charter (v0.6.0, providers v2)

Since v0.6.0 the charter can name a provider of the Root's model catalog directly (`init-root catalog status` shows
the catalog; docs/root/catalog.md). The Root takes the provider's host, paths and prices from the signed catalog, so
the charter lists only the models and their levels:

```toml
[providers.openrouter]                       # any id the catalog has: deepseek, anthropic, openai, google, xai, …
models = { "anthropic/claude-sonnet-5.5" = 0 }
# data_collection = "allow"                  # gateways only; the default "deny" pins OpenRouter's data policy

[providers.azure]                            # a cloud provider with params (only [a-z0-9-], so none can inject a host)
params = { resource = "my-foundry" }         # host {resource}.services.ai.azure.com
models = { "my-sonnet" = { min_level = 0, catalog = "claude-sonnet-5-5" } }   # a deployment name → its catalog row
```

- This works in a schema-1 charter next to its `[actions.providers]` table (the table keeps routing what it routed),
  and in a schema-2 charter (`schema_version = 2`), where `[actions.providers]` keeps only its volume limits
  (`requests_per_day`, `bytes_per_day`, `rate_per_min`, `min_level`, `enabled`) and every provider is a
  `[providers.<id>]` entry. One provider id is one entry: `deepseek` stays in `[actions.providers]` in schema 1.
- Prices: a model is billed at its catalog row. `[providers.<id>.price."<model>"]` overrides it with your own price
  (decimal USD per 1M tokens: `input`, `cached_input`, `output`, `cache_write = { "5m" = …, "1h" = … }`). Rows the
  catalog marks unverified are off until `[catalog] accept_unverified = ["<provider>/<model>"]` (or `"<provider>/*"`).
- A catalog-priced model is billed by the Root's meter at its row's price for the time window, long-context tier and
  dated change in force, times the multipliers and endpoint factors the request and the provider's params select
  (docs/root/catalog.md).
- Only the provider's catalog routes are forwarded; any other path is refused before a key is attached. A gateway
  request must pin the routing the catalog row names (OpenRouter: `provider.only`, no fallbacks, `max_price`), and the
  Root refuses provider-side tools, stored conversations and remote image URLs on every provider (root/egress.md §3.5a).

### Amazon Bedrock (v0.6.0, PV-15a)

Bedrock is two catalog providers, one per AWS endpoint, each signed with AWS Signature Version 4 for its own service:

| Provider | What it serves | Host (from `region`) | Route | SigV4 service |
|---|---|---|---|---|
| `bedrock-mantle` | Claude through Bedrock Mantle's Messages API: `anthropic.claude-opus-5-5`, `anthropic.claude-sonnet-5-5`, `anthropic.claude-haiku-5-5`, `anthropic.claude-fable-5-1` | `bedrock-mantle.<region>.api.aws` | `POST anthropic/v1/messages` | `bedrock-mantle` |
| `bedrock` | OpenAI's models through bedrock-runtime's Responses API, by system inference profile: `global.openai.gpt-6.1-sol`, `us.openai.gpt-6.1-sol` | `bedrock-runtime.<region>.amazonaws.com` | `POST openai/v1/responses` | `bedrock` |

No official Bedrock price was read for this release, so every Bedrock row ships disabled with that reason: a model
works once the charter prices it, at exactly the charter's numbers (no catalog factor applies). Copy them from your
AWS price list:

```toml
[providers.bedrock-mantle]
params = { region = "us-east-1" }            # 1–63 of a-z, 0-9 and -: it names the host
models = { "anthropic.claude-sonnet-5-5" = 0 }
[providers.bedrock-mantle.price."anthropic.claude-sonnet-5-5"]
input = "3.00"                               # example numbers: decimal USD per 1M tokens from your AWS price list
cached_input = "0.30"
output = "15.00"
cache_write = { "5m" = "3.75", "1h" = "6.00" }

[providers.bedrock]
params = { region = "us-west-2" }
models = { "global.openai.gpt-6.1-sol" = 0 }
[providers.bedrock.price."global.openai.gpt-6.1-sol"]
input = "2.00"
cached_input = "0.20"
output = "10.00"
cache_write = { "30m" = "2.50" }             # AWS bills GPT-5.6+ cache writes at 1.25× input, 30-minute TTL only
```

Then store an AWS access key for each provider, which the TUI's `/key <id>` or the CLI asks for field by field
(`access_key_id`, `secret_access_key`, and a `session_token` for temporary credentials):

```bash
init-root keys set bedrock-mantle --kind aws
init-root keys set bedrock --kind aws
```

- Neither endpoint answers a free models request to these clients, so `keys set` cannot test the key: it says
  `verified: skipped`, and a wrong key shows up as `upstream.auth` (HTTP 403) on the first request. The key needs
  `bedrock-mantle:CreateInference` for Claude and `bedrock:InvokeModel` (on the inference profile and your default
  project) for the OpenAI models.
- For single sign-on, `auth = "command"` with `command = { argv = [...], format = "aws-credential-process" }` (rule
  C22, above) instead of a stored key: the Root signs with what the program prints.
- The Root signs the exact bytes it sends (`content-type`, `host`, `x-amz-content-sha256`, `x-amz-date`, and
  `x-amz-security-token` with a session token) and needs your clock within 5 minutes of AWS's.
- `store` must be `false` on `bedrock` (Bedrock keeps a stored response 30 days), and `background`,
  `previous_response_id` and server-side tools are refused; `bedrock-mantle` refuses `container` and `fallbacks`.
  The body sends neither binding beta to Bedrock Mantle nor `prompt_cache_key` to bedrock-runtime, which do not list
  them.
- Not built: Bedrock's Converse API (other model families, PV-15b), Bedrock API keys (bearer tokens), and Mantle's
  own OpenAI-compatible paths (`/v1/responses`, the GPT OSS models). Nothing here has run against AWS: the signature
  matches curl's for the same request, and the streams are AWS's and Anthropic's documented ones.

An owner endpoint that is not in the catalog is a custom provider, https only:

```toml
[providers.corp-gw]
kind = "custom"
base_url = "https://llm.corp.example:8443/v1"
api = "chat_completions"                      # chat_completions | responses | messages | gemini_generate | gemini_interactions | converse
dialect = "generic"                           # the default for chat_completions
auth = "bearer"
models = { "corp-coder-1" = { min_level = 0, price = { input = "1.00", cached_input = "0.10", output = "3.00" } } }
```

With the `generic` dialect a streaming Chat request must ask for usage (`stream_options.include_usage`), or the Root
refuses it (`class.unmetered`): a stream without usage cannot be metered. For a server that rejects `stream_options`,
keep it as a schema-1 alias (above) with `chat_stream_usage = false`. `charter check` names every error with its key.

## Sign in with ChatGPT: `openai-chatgpt` (v0.6.0, preview)

> **Not live-tested.** Covered by offline tests against a loopback stand-in issuer only (lane DIA's
> `init-mockllm --oauth`); it has not been run against OpenAI's live service.

The provider `openai-chatgpt` sends requests on the owner's ChatGPT plan instead of an API key. It is the only
plan provider, and it has its own id, so plan traffic never mixes with API-key traffic. With charter schema 1, a
model class lists it like any other provider:

```toml
[actions.providers]
destinations = ["api.openai.com:443"]
methods = ["POST"]
paths = ["v1/responses"]

[actions.providers.providers.openai-chatgpt]
host = "api.openai.com:443"
api = "responses"
auth = "oauth_pkce"
requests_per_day = 1500     # optional; 1–1000000
```

Rule C11 refuses `auth = "oauth_pkce"` for any other provider id or any other `api`, and `requests_per_day` with
any other `auth`. `requests_per_day` (default 1,500) is the most plan requests the Root lets out per owner day. Its
counts are in `ROOT_HOME/state/plan-openai-chatgpt.json`, so a restart does not reset them. OpenAI's own weekly
limit per connected app (chatgpt.com, Settings, Usage) is the outer bound. No money is reserved or charged for a
plan request; its usage tokens are still counted.

There is no key to set. Sign in with `init-root login openai-chatgpt` (`--manual` over SSH, `--port N`,
`--no-browser`), sign out with `init-root logout openai-chatgpt`, and choose background use with
`init-root login openai-chatgpt --background on|off` ([the guide](guide.md#sign-in-with-chatgpt-preview) explains
each). `keys delete` does not sign out. The tokens are the store item `oauth/openai-chatgpt`, kept where
`[keys] store` says: `ROOT_HOME/keys/oauth/openai-chatgpt.json` (0600) or the keychain, and `keys move` moves them
with the other items. `keys check` shows them as the row `oauth/openai-chatgpt`: `present` when signed in, `missing` when
not. Before a sign-in, a request to the provider is refused with `class.disabled`, naming the login command. The
sign-in endpoints at `auth.openai.com` are compiled into the Root and only the Root reaches them; each call is a line
in `ROOT_HOME/egress/auth.jsonl` (time, endpoint path, provider, status; never a token).

Before it attaches a token, the Root applies the plan policy. Without background consent, a request goes out only
when the kernel labelled it `x-egress-scope: live` and the Root has an owner turn open. With consent, `live`,
`member` and `gate` pass. A refusal is 403 `plan.consent` or 429 `plan.exhausted` (`retryable: false`); neither is a
ceiling hit, demotes or is retried. The kernel also refuses a plan request from any process other than the live
body (403 `plan.tool`), so a tool the agent starts cannot use the plan, and the Root refuses every request, for the plan
or not, from any process other than the live kernel (403 `peer.not_kernel`, alert `egress_peer`; v0.6.0), so a
self-change's test code cannot either. The plan policy checks that again itself (`plan.tool`). Sealed runs never use
the plan.
On OpenAI's answers: 429
`subscription_sharing_usage_limit_exceeded` becomes `plan.exhausted` (not retried), another 429 is relayed as it
came, 403 `subscription_sharing_user_not_eligible` stops the provider until the next sign-in, any other 403 is
`upstream.auth` (not retried), and a 401 makes the Root refresh once. A mid-stream `response.failed` reaches the
agent as it came; this build does not map it.

| Alert | What happened | What to do |
|---|---|---|
| `login_required` | OpenAI ended the session at a token refresh; the tokens are deleted | `init-root login openai-chatgpt` |
| `plan_background` | a background step (a gate, a fleet member, or work outside your turn) was refused: no consent | nothing, if the plan should serve only your turns; otherwise a pay-per-token model for that step, or `init-root login openai-chatgpt --background on` |
| `plan_exhausted` | the day's `requests_per_day`, or OpenAI's usage limit, is reached | wait for the next owner day, or raise `requests_per_day` (then `charter check --apply`); for OpenAI's limit, see or raise it at chatgpt.com: Settings, Usage ("Manage usage") |
| `egress_peer` | a process other than the kernel, such as a self-change's test code in the kernel's sandbox or another program of yours, sent a request straight to the Root's egress socket; refused (any provider, the plan or not) | nothing: the request never left; if it repeats, look at the self-change being tested (`/root status`). A script of yours that read `run/egress.sock` for the money block reads `init-root egress stats` instead |
| `plan_tool` | the plan policy's own check of the same thing (a second layer under `egress_peer`, which a release build reaches first) | as `egress_peer` |
| `plan_not_eligible` | OpenAI says this ChatGPT account may not use its plan in other apps | sign in with another account, or use a provider with an API key |
| `plan_revoke` | the sign-out deleted the tokens, but OpenAI did not confirm the revocation | disconnect INIT Agent in ChatGPT: Settings, Connected apps |

## Usage options and cost interpretation

`chat_stream_usage=true` requests the standard final streamed usage chunk. Set it to
`false` if a compatible server rejects `stream_options`; the field is then omitted.
Before v0.6 the running body left the request out even when this was `true` (only the
adapter's own test path sent it), so such servers reported no usage and Root booked
estimates; v0.6 sends it on every request.
If the server supplies no usage, Root records an estimate and marks token totals
incomplete. Turning the option off does not turn unknown usage into zero usage.
The flag applies to generic Chat aliases; native Messages/Responses use their own
stream usage events and built-in DeepSeek behavior is unchanged.

`request_max_tokens` caps every request, including compaction and retries.
`default_max_tokens` is the normal request target, bounded by that cap.
`max_output` and `context_window` describe the model. These values must be positive,
consistent, and accepted by the upstream server. One body process selects one descriptor;
changing the selected descriptor requires a body restart.

Root logs the configured provider alias on the start record; its matching end record
contains usage/cost under the same request ID. Native Messages input totals include
uncached input, cache reads and cache creation; Responses/Chat include the provider’s
total input count. Do not add cache-read counts to those totals again.

Costs are tariff-based estimates, not invoices. Root tariffs are shared by model ID
within an action class, so two gateways charging differently for the same model ID
cannot have different Root tariffs in one class. Separate model classes can isolate
live tariffs, but sealed lanes currently accept only the `providers` class, so this is
not a complete solution for provider-specific sealed pricing. Root prices cache writes
at the model's `cache_write_musd_per_mtok` (5-minute or single-class writes) and
`cache_write_1h_musd_per_mtok`; `providers add` writes the catalog's write prices, and a
model without them bills writes at twice its input price, so the Root never under-counts
(v0.5.0). Kernel proxy schedules/tiers give the kernel's own estimate, which no
owner-facing figure shows since v0.5.3: the Root's ledger prices every request (DeepSeek at
its peak price around the clock, an upper bound). Root settled-live totals exclude
sealed/twin totals, which stay in their own ledgers.

**Price drift (v0.5.3).** When a provider reports a usage class the charter has no price
for (a new cache TTL, audio tokens on a gateway), the Root books those tokens at the
model's dearest price, at most the request's reservation and never at 0, flags the
request `price_drift` (its `end` record lists the fields under `drift`) and raises an
alert naming the provider, model and fields. The charter cannot price a field the Root's
usage reader does not know: a Root release that reads it prices it exactly, and until then
the dearest price is its bound. A stream cut before its final usage (Anthropic's `message_start`
carries only the input) is booked with its output at the request's `max_tokens`. Product USD fields are observe-only; manual stop remains available.
External benchmark spending caps are enforced by the benchmark harness separately.

**Price modifiers and the model catalog (v0.6.0).** The Root now carries a model catalog with prices
(docs/root/catalog.md; `init-root catalog status`). With the charter written as above, the charter's tariff stays
the price the Root bills: it replaces the catalog's price for that model, so nothing changes in what a request
costs. One thing is new: a request that sets a price modifier (`service_tier`, `speed` or `inference_geo`) to a
value other than `default`, `auto`, `standard` or `global` is refused with `403 class.unpriced` unless the model's
catalog row prices that value (`service_tier: "flex"` at ×0.5, for example), because the tariff alone cannot say
what it costs. INIT's own body never sets one; a gateway that needs one needs a catalog row for it. When a response
reports a value the row does not price (a provider that served a dearer tier on its own), the Root books the request
at the dearest factor it knows, at least ×2, and raises the alert `price_drift` (from v0.6.0; before, the row's own
largest factor, which could be ×1). A Gemini request with inline audio is booked the same way: Gemini prices audio
above text, and the Root has no audio price, so the audio tokens count at the model's dearest price.

**A model the catalog prices (v0.6.0).** Leave the price keys out of a model's entry (`min_level` only) and the Root
prices it with its catalog row `<provider>/<model>` (`init-root catalog status`; the rows are docs/root/catalog.md's):
long-context tiers (gpt-6.1-sol's above 272K tokens), cache writes by TTL, OpenAI's 12-hour writes, dated price changes,
and DeepSeek's off-peak price under the conservative rule. A model with no enabled row is refused (`class.unpriced`).
With prices in the entry, as above, the Root bills those, exactly as before, and refuses a request for 12-hour cache
writes (`prompt_cache_options.ttl = "12h"`), which a charter tariff cannot price.

## Compatibility boundaries

Implemented configuration covers Chat Completions, Responses and Messages dialects
with exact destinations and bounded output, native stream/tool parsing and usage taps.
Credentials support bearer tokens, `x-api-key`, or explicit local no-auth. Remote
connections use HTTPS; local loopback uses HTTP. Redirects and ambient `HTTP_PROXY` /
`HTTPS_PROXY` settings are disabled: configure an API gateway as the destination itself.

Not implemented by these schema-1 examples (v0.6.0's `[providers.<id>]` adds some, in the next paragraph): native Gemini or native Ollama codecs;
Bedrock's routes; Azure-specific `api-key` authentication and deployment/query contracts;
arbitrary auth headers, OAuth token refresh (except Sign in with ChatGPT's, above), mTLS/custom trust configuration; WebSockets;
automatic model discovery/qualification; generic vision; or guaranteed compatibility
with every model’s reasoning extensions. A gateway may translate some of these services
into a supported dialect, but that gateway must be independently configured and tested.

v0.6.0 adds the catalog's providers through `[providers.<id>]` (Catalog providers in the charter, above), with the
auth kinds their catalog rows list (bearer; Anthropic's `x-api-key`; Azure's `api-key` or Entra; Google's API key;
the ChatGPT plan; Bedrock's `aws_sigv4` or an owner `command`); custom `https` providers with `bearer`, `x-api-key`,
`api-key` or `goog-api-key`; in a schema-1 provider table, the Root's other kinds (`aws_sigv4` with `region` and
`service`, `google` service accounts and ADC, `azure_entra`, an owner `command`, rule C22); and local servers
(`init-root local add`). Gemini generateContent runs through the Root, which meters it by its output cap
(`generationConfig.maxOutputTokens`, at most one candidate). Bedrock's Messages (Mantle) and Responses
(bedrock-runtime) routes run through the Root, its rows disabled until the charter prices them (Amazon Bedrock,
above). Not in v0.6.0: Gemini's Interactions API and Bedrock Converse are not built. None of these has run against
a live endpoint; `/model` marks each such model `not live-tested`.
Production test mode is separate: it refuses remote endpoints and requires test-prefixed
credentials for authenticated loopback fixtures. Local production inference does not
require enabling test mode.

Offline regression tests cover descriptor validation/options, native alias identity and
payloads, canonical routes, tool/usage stream fixtures, and Root local no-auth admission.
They do not replace live endpoint qualification or the multi-OS release tests.
