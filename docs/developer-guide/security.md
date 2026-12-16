# Security

This page explains the security invariants every change must keep, where the code enforces each one, the threats they address, and a checklist for reviewing a change.

The WebUI holds the keys to your gateways and has no login. Anyone who can send it requests acts as your gateway identity. Its defenses therefore focus on who can reach it and what a request can do.

## Invariants and where they live

| Invariant | Enforced in |
|---|---|
| Every gateway message sent to the browser is redacted | `ProtoJson` in `backend/src/http/proto_json.rs` calls `redact::redact` (`backend/src/redact.rs`) |
| Requests that echo `[redacted]` back are refused | `redact::has_mask`, checked in `call` in `backend/src/http/calls.rs` |
| The browser reaches only allowlisted methods | `ALLOWED` and `lookup` in `backend/src/rpcs.rs`; `call` returns 404 otherwise |
| Sandbox-token, supervisor, peer and credential-export RPCs are never allowlisted | Review rule; `sensitive_methods_are_not_allowlisted` in `rpcs.rs` covers part of it |
| Every non-GET request and WebSocket upgrade passes Origin and CSRF checks | `check` in `backend/src/http/guard.rs`, applied to the whole router in `backend/src/http/mod.rs` |
| Writes respect `--read-only` | `call` (for `Write` methods), `exec` in `http/terminal.rs`, `write_op` in `http/files.rs` |
| Writes are audited without credentials or bodies | `AuditLog` and `target` in `backend/src/audit.rs` |
| Loopback by default; unknown `Host` headers are rejected | `--addr` default in `backend/src/config.rs`; `allowed_hosts` in `backend/src/state.rs`; `check` in `guard.rs` |
| `script-src 'self'`, no third-party CDNs or fonts | `CSP` in `backend/src/http/mod.rs`; `frontend/public/theme-init.js`; `@fontsource-variable/geist` |
| OAuth codes, PKCE verifiers, tokens and `state` never leave the backend | `backend/src/oauth/`: fixed error texts, `Tokens` with a redacted `Debug` and no `Serialize`, `state` only inside the authorization URL; tests in `backend/tests/oauth.rs` (`no_secret_reaches_logs_or_audit`) and, for provider authorization, `authorize_round_trip_saves_material_without_leaking` in `backend/tests/api.rs` |
| Request logs record the path, never the query | `make_span_with` on the `TraceLayer` in `backend/src/http/mod.rs` |
| Only `registry_write.rs` writes the CLI registry, never through a symlink | `RegistryWriter` and `RegistryTxn` in `backend/src/gateway/registry_write.rs` |
| No `unsafe` code | `unsafe_code = "forbid"` in `backend/Cargo.toml` |

## Request guards

`guard` in `backend/src/http/guard.rs` runs before every route, in this order:

1. **Host allowlist.** `Host` must be the listen address, `127.0.0.1:<port>`, `localhost:<port>`, `[::1]:<port>`, or a value from `--allowed-host`. Otherwise 421.
2. **Cross-site refusal.** For `/api/*`, `Sec-Fetch-Site` must be empty, `same-origin` or `none`. Otherwise 403. Pages themselves may still be opened from links.
3. **Origin and CSRF.** For any method other than GET and HEAD, and for any WebSocket upgrade:
   - `Origin` must equal `http://<Host>`.
   - The CSRF token must match: the `X-CSRF-Token` header, or the `csrf` query parameter for WebSocket upgrades. The comparison is constant-time (`subtle`).

The CSRF token is 32 random bytes made at startup (`state::random_token`). The browser gets it from `GET /api/session`, which the cross-site check protects.

## Other hardening

- Response headers on every route: `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, the CSP, and `Cache-Control: no-store` unless a route sets its own.
- CSP: `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`.
- Request bodies are limited to 4 MiB, file uploads to 64 MiB.
- Names in paths and `?workspace=` must match `^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$` (`backend/src/validate.rs`). Gateway names are checked separately in `registry.rs`.
- File paths must be absolute, without `..` or NUL, and are passed to `sh -c` as positional arguments (`backend/src/sandbox_fs.rs`). The sandbox policy still decides what the command may touch.
- The audit log is created with mode `0600`.
- The update check sends one request to GitHub's releases API at most every six hours and carries no gateway data. `--no-update-check` turns it off (`backend/src/about.rs`).

## Browser sign-in (OAuth)

Features that need OAuth tokens (provider refresh, gateway login) run the authorization-code flow with PKCE S256 inside the backend (`backend/src/oauth/`):

- The redirect URI is `http://127.0.0.1:<port>/callback`, and only when the WebUI listens on exactly `127.0.0.1`. Any other bind turns browser sign-in off (`oauth_redirect_uri: null`), because the identity provider would send the code to the browser machine's loopback.
- Discovery and the token endpoint follow no redirects, never skip TLS verification, time out after 10 s and read at most 64 KiB. Endpoints must be `https` (or `http` to loopback), and the published issuer must equal the configured one.
- `state` and the flow id are separate random tokens; the browser polls the flow id. A `state` works once: replayed, expired, cancelled or unknown values get a 403 page and no token request. `/callback` is outside `/api`, so the identity provider's cross-site redirect passes the guard, but a foreign `Host` is still refused (421) before the handler runs.
- The callback pages are static HTML without script and carry the usual CSP, `no-referrer` and `no-store`. An IdP `error=` is shown only when it is a registered RFC 6749 or OIDC code; `error_description` never is.
- The code, verifier and tokens are never in a response, a log line, an audit record or an error text. Request logs record the path only.
- Lifecycle limits bound memory: 8 flows in progress, one per feature key, 120 s to authorize, 10 s to exchange, 60 s to complete, 60 s of retention.

### Provider OAuth authorization

`backend/src/provider_oauth.rs` runs the CLI's `provider refresh authorize` in the backend:

- The refresh token exists only inside the completion handler (`Completion::run`). It goes into one `ConfigureProviderRefresh` request message and nowhere else: not in a response, a flow status, a log line, an audit record or an error text. A missing or blank refresh token fails with a fixed text before any gateway call.
- Start captures a snapshot: the provider's object id, type and `profile_workspace`, the resolved profile id and scope, the credential key, its strategy and normalized `refresh.token_url`, and the gateway registration's fingerprint. The completion re-captures it under a per-credential lock (`CredentialLocks`, keyed like the flow) and writes nothing if anything changed ("…changed during sign-in. Nothing was saved…") or if the flow was cancelled meanwhile (`oauth::flow_cancelled`). Configure and Rotate of one credential therefore never interleave, and the flow key allows one active authorization per credential.
- A completion answers within 50 s, under the flow's 60 s deadline. Configure and Rotate run in their own task that holds the credential lock, so a deadline never drops a write halfway and every write is audited. A save still unconfirmed at 50 s reports "the gateway has not confirmed the outcome of the request"; a rotation still running, or whose call ended without the gateway's verdict (a timeout, a broken connection, or an answer whose status is missing or says neither success nor failure), reports "Refresh material was saved, but the first rotation had not finished or was not confirmed…", and the dialog offers no retry. Only a confirmed rotation failure offers **Rotate now**, for the `credential_key` the start response returned.
- The discovered token endpoint must equal the profile's `refresh.token_url` after normalization; otherwise nothing is redirected.
- Audit: a `ProviderOAuthAuthorize` start entry and one outcome entry (from the completion, or from `on_failure` when the flow ended before it), plus one entry per gateway write (`ConfigureProviderRefresh`, `RotateProviderCredential`). Targets are only `provider`, `credential_key` and `step`; never material. Configure errors use `sensitive`'s fixed texts, and Rotate errors never carry the gateway's text.

## CLI registry writes

`backend/src/gateway/registry_write.rs` is the only code that writes `~/.config/openshell`:

- It writes a fixed set of names: per gateway `metadata.json`, `oidc_token.json` (0600), `oidc_login_prompt_required` (0600), `mtls/{ca.crt,tls.crt,tls.key}` (`tls.key` 0600), plus the root `active_gateway`. Directories are 0700. Every write is a temp file plus `rename` in the same directory.
- It refuses when the config root, `gateways/`, the gateway directory, `mtls/` or the target file is a symbolic link, checked before the writable probe and before every write. Races with other local processes that swap in a link between the check and the write are not prevented; an attacker who can do that already runs as your user.
- The writable probe creates and removes a temp file in `gateways/` on every check, so a read-only mount (the Docker image's `:ro`) reports `registry_writable: false`.
- Every change runs inside a `RegistryTxn`, which holds a per-gateway lock plus the registry lock (shared, or exclusive for create, remove and `active_gateway`), so token and marker changes, add, remove and logout are each one operation inside the WebUI.
- The OIDC token reader (`backend/src/gateway/oidc_token.rs`) reads only a regular file of at most 64 KiB. A symlinked `oidc_token.json` is now refused (reported as unreadable), where earlier versions followed it.

## Threat model

| Threat | Defense |
|---|---|
| Another user or host on the network reaches the port | Binds to `127.0.0.1:8787` by default. Changing `--addr` is the operator's choice; the README warns to put an authenticating proxy in front. |
| DNS rebinding: a malicious site resolves its name to `127.0.0.1` | The Host allowlist rejects the attacker's host name. |
| CSRF: a malicious page submits a form or `fetch` to the WebUI | Origin must match, and the request must carry the CSRF token, which a cross-site page cannot read. |
| Cross-site WebSocket hijacking | Upgrades need the same Origin and the token in the `csrf` query parameter. |
| Cross-site reads of gateway data | `Sec-Fetch-Site` refusal for `/api/*`; no CORS headers; `connect-src 'self'`. |
| Secret exfiltration through the UI | Secret fields are masked in every response; credential-export RPCs are not allowlisted. |
| A gateway error echoes request values (for example secret material) | Methods in `sensitive::SANITIZED` (`ConfigureProviderRefresh`, `CreateSecret`, `UpdateSecret`, `DeleteSecret`) return and audit a fixed text instead of the gateway's message (secret writes add `secretStale`, `secretInUse`, `noStorage`, classified on the server); the frontend submits values through `submitValueSafe` / `useValueSafeSubmit`, never `useMutation`, so they stay out of the TanStack caches; ErrorInfo reasons pass only from `openshell.nvidia.com` and `KNOWN_REASONS`, metadata never; the frontend shows them with `safeErrorMessage`. |
| Secret echo-back: the UI sends `[redacted]` back and overwrites a real credential | `has_mask` refuses the request with 400 before it reaches the gateway. |
| Script injection or a compromised CDN | `script-src 'self'`, no inline scripts, no third-party origins. |
| Clickjacking | `frame-ancestors 'none'` and `X-Frame-Options: DENY`. |
| Silent changes | Every write is recorded in the audit log, with its result. |
| An OAuth code or token leaks through the browser, logs or audit | The exchange runs in the backend; the browser sees only the flow id and the authorization URL; fixed texts; path-only request logs. |
| A replayed or forged OAuth callback | Single-use `state`, 120 s deadline, a separate flow id, PKCE S256, the Host allowlist on `/callback`. |
| A symlink in the CLI config redirects a registry write | Symlink checks from the config root down before every write; atomic rename. |
| Privilege escalation beyond the gateway identity | None possible through the WebUI: the gateway enforces roles on every call. |

Out of scope: an attacker who already runs code as your user can read the CLI credentials directly.

## Review checklist

Use this list for every pull request:

- [ ] Gateway responses go through `ProtoJson` (or `ProtoJson::into_value`), never raw `reflect::to_json`.
- [ ] New allowlist entries are unary, marked `Read` or `Write` correctly, and none of them issues tokens, exports credentials, or belongs to supervisors or peers.
- [ ] New non-GET routes and WebSocket routes sit under the main router, so the guard applies.
- [ ] New write routes check `s.read_only` and call `s.audit.record` with identifying fields only.
- [ ] No request body, policy body or credential reaches the audit log or `tracing` output.
- [ ] OAuth codes, verifiers, tokens and `state` stay in the backend; registry writes go through a `RegistryTxn`.
- [ ] User input that reaches a shell is a positional argument, never part of the script string.
- [ ] Path segments and query values are validated (`sandbox_name`, `Workspace::parse`, `check_path`).
- [ ] Frontend changes add no inline scripts, external scripts, fonts or CDN URLs.
- [ ] Frontend never sends `[redacted]` values back; secret inputs start empty.
- [ ] Tests cover the guard or redaction behavior you touched (`backend/tests/api.rs` has examples).
- [ ] No real credentials, tokens, personal paths or machine-specific settings in code or fixtures.

Report vulnerabilities privately through [GitHub security advisories](https://github.com/shaharia-lab/openshell-webui/security/advisories/new).

## Related

- [User guide: security](../user-guide/security.md)
- [Architecture](architecture.md)
- [Upstream OpenShell: blocked RPCs](upstream-openshell.md#rpcs-that-stay-blocked)
- [Testing](testing.md)
