# Backend

This page maps the Rust backend in `backend/`: its modules, its HTTP API, its error format, and how to extend and test it.

Stack: [axum](https://github.com/tokio-rs/axum) 0.8, [tonic](https://github.com/hyperium/tonic) 0.14 with prost, and [prost-reflect](https://github.com/andrewhickman/prost-reflect) 0.16. The crate forbids `unsafe` code (`[lints.rust]` in `backend/Cargo.toml`).

## Module map

| File or folder | Responsibility |
|---|---|
| `build.rs` | Compiles `proto/*.proto` into a client, a test server with default stubs, and a descriptor set |
| `src/main.rs` | Parses flags, binds, logs the mode and audit path, opens the browser with `--open` |
| `src/lib.rs` | `bind` builds `AppState`; `serve` runs axum until Ctrl+C or SIGTERM |
| `src/config.rs` | Command-line flags, each with an `OPENSHELL_UI_*` variable |
| `src/state.rs` | `AppState`, the Host allowlist, the random CSRF token |
| `src/error.rs` | `ApiError`, gRPC to HTTP status mapping, `reason` from `google.rpc.ErrorInfo` (`KNOWN_REASONS`) |
| `src/proto.rs` | Generated types and the embedded descriptor `POOL` |
| `src/reflect.rs` | Method lookup, proto JSON in and out, filling `workspace_scope`, clearing `request_id` |
| `src/redact.rs` | Masks `(openshell.options.v1.secret)` fields; detects echoed masks |
| `src/rpcs.rs` | `ALLOWED`: the methods the browser may call, each `Read` or `Write` |
| `src/audit.rs` | Append-only JSON-lines audit log |
| `src/sensitive.rs` | `SANITIZED`: methods whose gateway error messages are replaced by fixed texts (`TEXTS`) in responses and the audit log |
| `src/convert.rs` | CLI-style policy and provider-profile YAML or JSON to proto |
| `src/workspace.rs` | The `?workspace=` value and its `WorkspaceSelector` |
| `src/validate.rs` | Name regex, `since` durations, clamped integer query values |
| `src/exec.rs` | Non-interactive exec over `ExecSandboxInteractive` with chunked stdin |
| `src/sandbox_fs.rs` | Sandbox file operations on top of `exec` |
| `src/files.rs` | `tail` of a local file |
| `src/about.rs` | WebUI and CLI versions, cached latest-release check |
| `src/gateway/registry.rs` | Reads the CLI gateway registry; `is_gateway_name` |
| `src/gateway/registry_write.rs` | The only writer of the CLI registry: `RegistryWriter` (`is_writable`, `exists`, `fingerprint`) and `RegistryTxn` guards (`transaction` shared, `transaction_exclusive` for create, remove and `active_gateway`); atomic writes with CLI modes, symlinks refused |
| `src/gateway/oidc_token.rs` | Read side: `TokenState` and `token_state`, the OIDC token file's state, bounded read, symlink refused; the client's bearer token comes from the same parser. Write side: `OidcTokenBundle`, `bundle_from_tokens`, `to_json` (the CLI's format) and the `TokenSummary` that `/api/gateways` reports |
| `src/gateway/login.rs` | OIDC gateway login and logout: settings, scopes and parameters as the CLI builds them, `LoginTicket`, `register`, `flow_spec`, `complete`, `logout`, `annotate_token_states` |
| `src/gateway/client.rs` | Channel per gateway: mTLS, OIDC, plaintext; unary and server-streaming calls |
| `src/gateway/codec.rs` | `DynamicCodec` for `DynamicMessage` |
| `src/gateway/mod.rs` | `Gateways`: connection pool, `call`, `call_json`, `list_all` |
| `src/oauth/` | Browser sign-in: `discover` (OIDC discovery), PKCE S256, the code exchange, and `Flows`, the in-memory flow store with keys, deadlines and single completion |
| `src/local/` | `docker.rs` container stats, `gateway_log.rs` local gateway log, `command.rs` CLI runner |
| `src/http/mod.rs` | Router, layers, security headers, CSP |
| `src/http/guard.rs` | Host, `Sec-Fetch-Site`, Origin and CSRF checks |
| `src/http/reads.rs` | Read routes and their factories |
| `src/http/calls.rs` | Session, about, the generic call endpoint, convert, audit |
| `src/http/watch.rs` | SSE watch |
| `src/http/terminal.rs` | WebSocket terminal |
| `src/http/files.rs` | File browser routes |
| `src/http/local.rs` | Local containers and gateway log routes |
| `src/http/oauth.rs` | `GET /callback` (static pages) and the flow status route |
| `src/http/gateway_auth.rs` | Gateway login and logout routes |
| `src/http/proto_json.rs` | `ProtoJson`, the redacting response type |
| `src/http/assets.rs` | Embedded frontend and SPA fallback |

Keep domain logic outside `http/` so you can test it without HTTP. Handlers stay thin.

### OAuth flows and registry writes

PR 6 adds no route that starts a flow or writes the registry; features do that from their own write routes (which check `--read-only`, pass the guard and audit). A feature builds a `FlowSpec` (discovery, client id, scopes, extras, optional `key`, `on_tokens`, optional `on_failure`) and calls `s.oauth.start`, which returns `{flow_id, authorize_url}` for the browser.

- Lifecycle: `Pending → Exchanging → Completing → Succeeded | Failed`, or `Pending → Expired | Cancelled`. Only `Pending` has the 120 s deadline; the exchange has 10 s and `on_tokens` 60 s. Finished flows stay visible for 60 s. A 5 s sweep expires flows nobody polls.
- At most 8 non-terminal flows and one non-terminal flow per key (`provider-oauth:{gw}:{workspace}:{provider}:{credential_key}`, `gateway-login:{name}`). A new start cancels an older pending flow with the same key and is refused (409) while that key is completing. `cancel_key` cancels a pending flow or marks a completing one so it ends `cancelled`.
- `on_failure` fires once, with a fixed text, whenever a flow ends without `on_tokens` running to completion. Hooks never run under the store lock.
- `cancel_key` cannot stop an `on_tokens` that is already running, so a handler calls `oauth::flow_cancelled()` inside its registry transaction, right before it commits, and writes nothing when it is true. Without that check, a logout that lands during a login completion would be undone. A panicking `on_tokens` ends the flow `failed` ("the sign-in could not be completed") and frees its key.
- Registry changes go through `s.registry_writer.transaction(name)` (or `transaction_exclusive` for create, remove and `active_gateway`); the guard holds the locks until it drops.

### Gateway login and logout

`POST /api/gateways/{name}/login` starts the flow with key `gateway-login:{name}` and returns `{flow_id, authorize_url}`; `POST /api/gateways/{name}/logout` returns `{}`. Login start captures a `LoginTicket` inside the gateway's transaction: the registration fingerprint (SHA-256 of `metadata.json`) the gateway's logout epoch and a start number (`Inner.login_epochs`). Discovery runs without the transaction; then `login::register` takes it again, re-checks the ticket and registers the flow while holding it. A start overtaken by a logout or by a newer login that already has its flow is refused and leaves that flow alone, so the newest login wins; a newer start that failed before it got a flow does not count. `Flows::start` and `cancel_key` run `on_failure` hooks while the transaction is held, so a hook must never take one. Completion runs `login::complete` inside `transaction(name)`: it refuses when the fingerprint changed or is gone (`the gateway was removed during sign-in` never recreates the directory), when the epoch moved, or when `oauth::flow_cancelled()` is true, and otherwise writes `oidc_token.json` and removes `oidc_login_prompt_required`. Logout calls `cancel_key` first (a completion waiting for the transaction sees it), then in one transaction bumps the epoch, calls `cancel_key` again (for a flow registered in between), removes the token and writes the marker. Each login flow writes exactly one `GatewayLogin` audit entry (from `on_tokens` or `on_failure`), each logout one `GatewayLogout`. `gateway/oidc_token.rs` holds PR 6's read side and PR 12's write side; the conformance fixture `src/gateway/testdata/oidc-token-bundle.json` (copied from upstream `sdk/conformance/`) pins the format byte for byte. No re-dial is needed after a login: the gateway client re-reads the token file on every call, and the pool key (`endpoint|auth_mode`) does not change.

## API routes

Verified against the `routes()` functions merged in `backend/src/http/mod.rs`. Sandbox routes take `?workspace=` (`*` for all workspaces, empty for `default`).

| Method and path | Handler | Purpose |
|---|---|---|
| `GET /api/session` | `calls.rs` | CSRF token, read-only flag, `registry_writable` (writable probe on every call), `oauth_redirect_uri` (`null` unless the WebUI listens on `127.0.0.1`) |
| `GET /callback` | `oauth.rs` | OAuth redirect target, outside `/api`. Static HTML without script: 200 complete, 403 unknown/used/expired/cancelled `state`, 400 failed, 409 cancelled during completion. `HEAD` answers 200 and touches no flow |
| `GET /api/oauth/flows/{id}` | `oauth.rs` | `{status: pending\|completing\|succeeded\|failed\|expired\|cancelled, error?}`; 404 `unknown sign-in` for unknown or malformed ids |
| `GET /api/about` | `calls.rs` | WebUI version, CLI version, update check |
| `GET /api/gateways` | `reads.rs` | Registered gateways; OIDC entries carry `oidc_token: valid\|expired\|missing\|unreadable` |
| `POST /api/gateways/{name}/login` | `gateway_auth.rs` | Starts an OIDC gateway login: `{flow_id, authorize_url}`. 400 not OIDC / no issuer / Cloudflare, 403 read-only or registry not writable, 404, 409 a login is completing, or this start was overtaken by a logout, a newer login or a registration change, 502 IdP, 503 sign-in unavailable |
| `POST /api/gateways/{name}/logout` | `gateway_auth.rs` | Cancels any login, removes `oidc_token.json`, writes the login-prompt marker: `{}`; audited |
| `GET /api/gw/{gw}/health` | `reads.rs` | `Health` |
| `GET /api/gw/{gw}/whoami` | `reads.rs` | `GetCurrentUser` |
| `GET /api/gw/{gw}/info` | `reads.rs` | `GetGatewayInfo` |
| `GET /api/gw/{gw}/workspaces` | `reads.rs` | `ListWorkspaces` (all pages) |
| `GET /api/gw/{gw}/{sandboxes,providers,profiles,services,templates}` | `reads.rs` | Paginated lists, workspace-scoped |
| `GET /api/gw/{gw}/secrets?workspace=` | `reads.rs` | `ListSecrets` (all pages); one named workspace only, `*` is a 400 `pick one workspace: secrets are per workspace` |
| `GET /api/gw/{gw}/secrets/{name}?workspace=` | `reads.rs` | `GetSecret`; one named workspace only |
| `GET /api/gw/{gw}/sandboxes/{name}` | `reads.rs` | `GetSandbox` |
| `GET /api/gw/{gw}/sandboxes/{name}/policy` | `reads.rs` | `GetSandboxPolicyStatus` |
| `GET /api/gw/{gw}/sandboxes/{name}/effective-policy` | `reads.rs` | Policy fields of `GetSandboxConfig` |
| `GET /api/gw/{gw}/sandboxes/{name}/policy-history` | `reads.rs` | `ListSandboxPolicies` without bodies |
| `GET /api/gw/{gw}/sandboxes/{name}/logs` | `reads.rs` | `GetSandboxLogs`; `n`, `source`, `level`, `since` |
| `GET /api/gw/{gw}/sandboxes/{name}/watch` | `watch.rs` | SSE over `WatchSandbox` |
| `GET /api/gw/{gw}/sandboxes/{name}/exec` | `terminal.rs` | WebSocket terminal |
| `GET`, `DELETE /api/gw/{gw}/sandboxes/{name}/files?path=` | `files.rs` | List a directory, delete a path |
| `GET`, `PUT /api/gw/{gw}/sandboxes/{name}/files/content?path=` | `files.rs` | Download, upload (up to 64 MiB) |
| `POST /api/gw/{gw}/sandboxes/{name}/files/mkdir?path=` | `files.rs` | Create a directory |
| `POST /api/gw/{gw}/call/{method}` | `calls.rs` | An allowlisted method, proto JSON body. `?scope=platform` drops the workspace for provider profile methods |
| `POST /api/convert/policy`, `POST /api/convert/profile` | `calls.rs` | CLI YAML, proto YAML or proto JSON to proto JSON |
| `GET /api/audit?n=` | `calls.rs` | Last audit entries |
| `GET /api/local/containers` | `local.rs` | Docker containers and stats |
| `GET /api/local/gateway-log?n=` | `local.rs` | Local gateway log lines |

Anything else under `/api/` is a JSON 404 from `assets.rs`.

## Error format

Every handler returns `ApiResult<T>`. `ApiError` renders as:

```json
{"error": "not yours", "code": "PermissionDenied"}
```

- `code` is present only when the error came from the gateway (`error::code_name`).
- The HTTP status follows `error::http_status`: `InvalidArgument`, `FailedPrecondition` and `OutOfRange` map to 400, `NotFound` to 404, `AlreadyExists` and `Aborted` to 409, `PermissionDenied` to 403, `Unauthenticated` to 401, `Unavailable` to 503, `DeadlineExceeded` to 504, `Unimplemented` to 501, anything else to 502.
- Guard failures use 421 (unknown Host) and 403 (cross-site, Origin, CSRF). Read-only refusals are 403 with `the WebUI runs in read-only mode`.

## Configuration flags

Flags live in `backend/src/config.rs`: `--addr`, `--open`, `--read-only`, `--audit-log`, `--gateway-log-dir`, `--allowed-host`, `--timeout-secs`, `--no-update-check`. Writes use a timeout of at least 60 seconds (`WRITE_TIMEOUT` in `backend/src/lib.rs`). The [configuration reference](../user-guide/configuration.md) documents each flag for users.

When you add a flag, add an `env = "OPENSHELL_UI_..."` attribute, thread it through `Inner` in `state.rs`, and update the user guide and the README table.

## Add a read route

A read that maps to one gateway method is one line in `routes()` in `backend/src/http/reads.rs`:

| Factory | Use for | Request it builds |
|---|---|---|
| `unary(method)` | Methods without arguments | `{}` |
| `list(method, items_field, scoped)` | Paginated lists | `{workspace_scope}` when `scoped`, plus paging |
| `sandbox_get(method, name_field)` | Per-sandbox reads | `{<name_field>: name, workspace_scope}` |

Write a custom handler only when the response needs shaping, like `effective_policy`. Return `ProtoJson` so the response is redacted. See [Recipes](recipes.md#add-a-read-route).

## Expose a gateway method

Add one line to `ALLOWED` in `backend/src/rpcs.rs` as `Read` or `Write`. The generic `POST /api/gw/{gw}/call/{method}` endpoint handles parsing, redaction checks, workspace scope, request ID, read-only mode and auditing. Then add it to `RpcMap` in `frontend/src/api/rpc.ts`. See [Recipes](recipes.md#expose-a-new-gateway-method) and the [blocked RPCs](upstream-openshell.md#rpcs-that-stay-blocked).

The unit test `every_allowlisted_method_exists_and_is_unary` fails if you add a name that is not a unary gateway method.

If the request carries values a gateway error could echo (secret material, argv, environment), add the method to `SANITIZED` in `backend/src/sensitive.rs` in the same change that allowlists it. A method-specific text goes into `TEXTS`, an arm of `method_text` and `frontend/src/api/sanitized-errors.json`; `fixed_texts_match_the_shared_fixture` fails until both sides match. The frontend shows such errors with `safeErrorMessage` from `src/api/errors.ts`, never `err.message`.

The workspace secret writes (`CreateSecret`, `UpdateSecret`, `DeleteSecret`) are listed there and have their own arm: `secretStale` (UpdateSecret and DeleteSecret only: reason `RESOURCE_VERSION_CONFLICT`, `Aborted`, or a `FailedPrecondition` about the resource version; CreateSecret carries no version, so its `Aborted` — creation interrupted by workspace cleanup — gets the generic `conflict` text), `secretInUse` (referenced by a provider refresh configuration) and `noStorage` (no credential storage), matched on the server; `namedOnly` is the 400 that `call` returns for `?workspace=*` (`rpcs::named_workspace_only`). `RevealSecret` and `SetSecretRefreshUse` are never allowlisted.

## Tests

| Kind | Where | How |
|---|---|---|
| Unit | `#[cfg(test)] mod tests` next to the code | Pure functions: parsing, redaction, audit targets, path checks |
| HTTP integration | `backend/tests/api.rs` | The full router against an in-process fake gateway |
| OAuth | `backend/tests/oauth.rs` | Discovery, code exchange, the flow lifecycle and `/callback`, against the shared fake issuer in `backend/tests/common/fake_issuer.rs` (`TokenMode` picks the token endpoint's answer) |

The fake gateway in `backend/tests/api.rs` implements the generated `OpenShell` trait. `build.rs` generates the server with default stubs, so unimplemented methods return `Unimplemented`. `harness(read_only)` starts the fake on a random port, writes a temporary registry entry named `fake`, and builds the router with a fixed CSRF token. See [Testing](testing.md#backend-integration-tests).

```bash
cd backend
cargo test                                   # all tests
cargo test --test api request_guards         # one integration test
cargo clippy --all-targets -- -D warnings
```

## Related

- [Architecture](architecture.md)
- [Recipes](recipes.md)
- [Testing](testing.md)
- [Security](security.md)
