# Providers and profiles

This page shows how to manage providers (the credentials sandboxes use) and provider profiles
(the provider types behind them). It is for anyone who gives sandboxes access to an API
without handing them the secret.

## How providers work

- A **provider profile** defines a provider type: which credentials it holds, how they are
  sent (for example as a header), and which endpoints and binaries it allows.
- A **provider** is one named set of credential values of that type, stored in the gateway.
- When you attach a provider to a sandbox, the sandbox sees placeholders, not the secrets. The
  sandbox proxy puts the real value into requests to the profile's endpoints. The provider
  also adds its own network rules (`_provider_*`) to the sandbox's effective policy.

For details, see Providers and Provider Profiles in the
[OpenShell documentation](https://docs.nvidia.com/openshell/latest/).

## The Providers page

**Providers** lists the providers in the selected workspace:

| Column | Shows |
|---|---|
| **Name** | The provider name |
| **Type** | Its profile ID |
| **Refresh** | How automatic credential refresh is doing (see below), or `—` when nothing refreshes |
| **Workspace** | Only in the **All workspaces** view |
| **Credentials** | Credential key names, never values |
| **Config** | Non-secret settings as `key=value` |
| **Expires** | The soonest credential expiry, or `never` |

Each row's menu has **Update credentials**, **Credential refresh** and **Delete**.

The **Refresh** badge shows the worst credential of the provider. Select it to open
**Credential refresh**.

| Badge | Meaning |
|---|---|
| **Refreshed** (green) | The last refresh worked |
| **Configured**, **Refreshing** | Set up but not refreshed yet, or a refresh is running |
| **Failing, retrying** (amber) | The last refresh failed; the gateway retries on its own |
| **Needs reauthorization**, **Needs configuration**, **Failing**, **Expired** (red) | The gateway cannot renew the credential without you. Sandboxes that use it lose access to its service until you fix it |

> [!NOTE]
> Secret values never reach the browser. After you save a credential, the WebUI cannot show
> it again. Where a secret field appears in a response, it reads `[redacted]`.

### Create a provider

You need at least one provider profile first. Select one workspace; **New provider** is
disabled in the **All workspaces** view.

1. Select **New provider**.
2. Enter a **Name** and pick a **Type (profile)**. The dialog lists the credentials that
   profile expects; required ones have a red asterisk.
3. Enter each secret. If a credential can use several environment variables, pick one in the
   menu next to it.
4. Optional: add **Other credentials** (extra secret environment variables, if the profile
   allows them) and **Config** values, such as a base URL or region.
5. Select **Create provider**.

CLI equivalent: `openshell provider create --name <name> --type <profile> --credential ...`.

### Update credentials

**Update credentials** opens a form with each existing credential key.

| Field | Effect |
|---|---|
| Secret (shows `unchanged`) | Leave empty to keep the stored value; type a new value to replace it |
| **Expires** | Set or change when the current value stops working; clear it to remove the expiry |
| **Remove** | Deletes that credential |
| **Add credentials** | Adds new keys. A key that already exists must be changed above. |
| **Config** | Edit values; removing a row deletes that key |

Select **Update provider**. Sandboxes that use the provider get the change without a restart.
The toast says how many sandboxes received it.

CLI equivalent: `openshell provider update <name> ...`, with `--credential-expires-at` for
expiry.

### Credential refresh and rotation

**Credential refresh** opens a side panel that shows how the gateway renews each credential.
For each refreshing credential you see its status, **Strategy**, **Expires**, **Next
refresh**, **Last refresh**, and any **Last error**, **Failure** or **Recovery** hint.

| Action | What it does | CLI equivalent |
|---|---|---|
| **Rotate now** | Asks the gateway to mint a new value right away | `openshell provider refresh rotate` |
| **Authorize in browser** (or the sign-in icon on a card) | Signs in with the issuer in a new tab, saves the refresh token as refresh material and rotates once | `openshell provider refresh authorize` |
| **Configure refresh** (or the gear icon) | Sets the **Strategy**, **Material** and optional expiry of the current value | `openshell provider refresh configure` |
| Trash icon | Stops refreshing: deletes the refresh material; the current value stays until it expires | `openshell provider refresh delete` |

Strategies offered: **OAuth2 refresh token**, **OAuth2 client credentials**, **Google service
account JWT**, **AWS STS assume role**, **GitHub App installation**, **External updater** and
**Static (no refresh)**.
Material names depend on the strategy and profile, for example `refresh_token`, `client_id`
or `role_arn`. Material values are stored as secrets. They are write-only: the form clears them
after every attempt, and an error never quotes them.

**Material from workspace secrets** takes material from a [workspace secret](secrets.md)
instead of a typed value: add a row, enter the material key and pick a secret. The gateway then
reads the value from the secret at each refresh, so replacing the secret's value updates the
provider from its next refresh.

- Only secrets of the provider's workspace that have allowed refresh endpoints are listed.
  Reveal-only secrets are not. If none qualifies, the form links to the **Secrets** page.
- When the WebUI knows the token endpoint the gateway will check, secrets whose allowed
  endpoints do not include it are shown disabled: "Not allowed for <url>". It follows the
  gateway's rule for the chosen strategy:
  - OAuth2 refresh token and client credentials: a typed `tenant_id` material selects
    `https://login.microsoftonline.com/<tenant>/oauth2/v2.0/token`; otherwise the token URL of
    the provider's own profile for this credential.
  - Google service account: the profile's token URL, or `https://oauth2.googleapis.com/token`
    when it declares none.
  - A `token_url` material key does not change the endpoint.

  In every other case (GitHub App installations, AWS STS, a templated or missing URL, a
  `tenant_id` taken from a secret, a profile the WebUI cannot read or could not reload) every
  listed secret can be picked and the gateway decides.
- If the secret list cannot be loaded (for example after you lose access), no secret is
  offered, not even ones listed before.
- **Save** checks the picked secrets again: a secret that was deleted, lost its allowed
  endpoints, or is not allowed for the endpoint known now is refused on its row before
  anything is sent. While the secret list cannot be loaded, every picked secret is refused on
  its row: "The secret list could not be loaded, so <name> cannot be checked." Remove the row
  or try again later.
- Each material key comes from one source: "A material key comes from either a value or a
  secret, not both" and "Each secret-backed material key can appear once" are refused in the
  form.
- On a gateway without workspace secrets the section says so; typed material still works.

CLI equivalent: `openshell provider refresh configure … --material-secret KEY=SECRET`.

#### Authorize in browser

**Authorize in browser** gets a refresh token for an OAuth2 refresh-token credential by signing
in with the identity provider, as `openshell provider refresh authorize <name> --credential <key>
--issuer <url> --client-id <id>` does. The WebUI server runs the sign-in: the refresh token is
saved as refresh material and never reaches the browser page, a log or the audit log.

Prerequisites:

- The credential's profile declares `oauth2_refresh_token` refresh and needs no material other
  than `refresh_token` and `client_id` (a public client). The dialog offers only such
  credentials, by their environment key (or by name for a credential without one). A
  credential with several environment keys is offered once per key. When the WebUI cannot read
  the provider's profile, it lists the provider's keys and the server checks when you start.
- A public OAuth client registered for the redirect URI `http://127.0.0.1:<port>/callback`.
- The WebUI listens on `127.0.0.1`. Otherwise the button is disabled: "Browser sign-in needs the
  WebUI on a loopback address (127.0.0.1)." It is also disabled in read-only mode.

Enter the **Issuer** (an `https` URL, `http` only for localhost) and the **Client ID**, then
**Authorize**. A new tab opens at the issuer. The issuer's discovered token endpoint must equal
the profile's `refresh.token_url` (case of the host, a default port and surrounding spaces do
not matter); otherwise nothing is opened. Scopes come from the credential's refresh scopes.

What can happen:

- Success: "Authorized <key>." and the refresh status reloads.
- "the issuer returned no refresh token…": the issuer did not grant offline access. Check the
  client's scopes and consent settings; some issuers need `offline_access` in the credential's
  refresh scopes.
- "Refresh material was saved, but the first rotation did not complete…": the refresh token is
  stored, but the first rotation failed. Check the refresh status and press **Rotate now** (in
  the dialog or on the card) to retry.
- "Refresh material was saved, but the first rotation had not finished or was not confirmed…":
  the refresh token is stored and the gateway may still be rotating, so the dialog offers no
  retry. Check the credential's refresh status on its card before you rotate again.
- "the gateway has not confirmed the outcome of the request": the gateway did not confirm in time
  that it saved the refresh token; the save may still finish. Check the credential's refresh
  status before you authorize again.
- "The provider, its profile or the gateway registration changed during sign-in. Nothing was
  saved; authorize again.": the provider was deleted and created again, its profile's token URL
  changed, or the gateway was registered again while the tab was open.
- "This sign-in was replaced by a newer one for the same credential.": you started another
  authorization for the same credential. Only one runs per credential; a new one is refused
  while another is finishing.

Closing the dialog does not cancel a sign-in in progress: finishing it in the other tab still
saves the material.

If no credential refreshes, the panel says so. Static credentials stay as entered until you
update them.

### Delete a provider

Select **Delete** and type the provider name to confirm. Sandboxes that use it lose its
credentials and network rules. You cannot undo this.

## Providers on a sandbox

### Attach at creation

The **New sandbox** dialog has a **Providers** section: search the workspace's providers by
name or type and tick the ones to attach. Endpoints the selected providers allow are listed under **Network access**, so you
need no rules for them. See [Sandboxes](sandboxes.md).

### Attach, detach and readiness

On a sandbox's **Overview** tab, the **Providers** section lists attached providers.

- **Attach**: pick a provider that is not attached yet, then select **Attach**. Its rules
  apply once the sandbox picks up the change.
- **Detach**: confirm, and the sandbox loses the provider's credentials and network rules.

Each attached provider shows its readiness: whether the sandbox has installed the provider's
credentials and policy. `Ready` means it is installed. `Persisted` and `Pending` mean the
gateway stored the change and the sandbox has not finished applying it. `Withheld` and
`Failed` need attention; the reason or error shows next to the badge. `Superseded` and
`Revoked` are past states. If readiness cannot be read, you see **Readiness unavailable** with
the error.

CLI equivalent: `openshell sandbox provider attach <sandbox> <provider>` and
`openshell sandbox provider detach <sandbox> <provider>`.

## The Provider profiles page

**Provider profiles** lists every profile you can use in the selected workspace: built-in
platform profiles and custom ones. Columns show the **Profile** (an `inference` badge marks
profiles usable for inference), **Category**, **Credentials** (environment variables, auth
style, header, refresh strategy), **Endpoints**, **Binaries** and **Source**.

Select a row, or **View** in its menu, to see the profile as YAML.

Custom profiles belong to one workspace, or to the platform (every workspace). The
**Source** column shows `user · workspace` or `user · platform`. In the **All workspaces** view the page shows **Pick a
workspace** instead of a list, because the gateway does not list profiles across workspaces.

### Import a profile

1. Select one workspace, then **Import profile**.
2. Pick the **Scope**: **Workspace `<name>`** (the default) or **Platform: every workspace**.
3. Paste the profile. The editor shows an example as a placeholder.
4. Select **Check** to have the gateway lint it without saving. Errors and warnings show
   with the field they refer to.
5. Select **Import**.

The profile is added to the selected workspace, or to the platform.

Only platform admins can import, edit or delete platform profiles; the gateway decides. If
you are not one, the dialog says **Only a platform admin can change platform profiles** above
the gateway's message. Import into a workspace instead, or ask an admin.

| Format | Example source |
|---|---|
| CLI YAML | A file you would pass to `openshell profile import -f` |
| Proto-shaped YAML | The gateway's protobuf field names |
| Proto JSON | JSON with the proto field names |

Only known spelling differences are converted, such as `category: other`. Unknown fields are
errors.

CLI equivalent: `openshell profile lint -f <file>` and `openshell profile import -f <file>`
(add `--global` for platform scope).

### Edit or delete a profile

Only custom profiles (source `user`) can be edited or deleted.

- **Edit** opens the profile as YAML. Select **Save profile**. Changes apply to providers of
  this type. If someone changed the profile in the meantime, the gateway rejects the update;
  reopen it and try again.
- **Delete** removes the profile. Providers of that type can no longer be created. The gateway
  refuses while providers still use it.

CLI equivalent: `openshell profile delete <id>`.

## Related

- [Policies and proposals](policies-and-proposals.md)
- [Sandboxes](sandboxes.md)
- [Concepts](concepts.md)
- [Security](security.md)
