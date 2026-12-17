# Secrets

This page explains workspace secrets and how to list, create, edit, replace and delete them in
the WebUI. It is for workspace admins who store refresh material, and for users who pick secrets
when they configure provider credential refresh.

## What a workspace secret is

A workspace secret is a named, write-only value stored by the gateway in one workspace, for
example an OAuth client secret or a private key. Provider credential refresh can use it as
**material**: the gateway reads the value when it mints a new credential.

- A secret is never injected into sandboxes.
- Its value can never be read back through the WebUI. The WebUI shows only metadata: name,
  description, labels, allowed refresh endpoints and when the value was last written.
- A secret may carry **allowed refresh endpoints**: the token endpoints its value may be sent
  to. Without them it is **reveal-only** and provider refresh cannot use it.

Secrets belong to one workspace. Creating, editing and deleting them needs the workspace admin
role (or platform admin); workspace users can list them and pick them for provider refresh.
The gateway needs configured credential storage; without it, it refuses to store secrets.

## Secret list

Select one workspace in the top bar and open **Secrets** in the sidebar (under
**Configuration**). With **All workspaces** selected, the page asks you to pick a workspace and
sends no request: secrets exist per workspace only.

| Column | Shows |
|---|---|
| **Name** | Secret name |
| **Description** | The description, cut to one line |
| **Labels** | `key=value` labels |
| **Allowed refresh endpoints** | The host of each endpoint (hover for the full URL), or **Reveal-only** |
| **Value updated** | When the value was last written |

Type in **Filter secrets** to search the list. **Secrets as JSON** below the table shows the
raw metadata (never a value).

If the gateway does not support workspace secrets (an older gateway), the page says "Workspace
secrets are not supported by this gateway." If your identity may not read them, it says "You
don't have access to workspace secrets in this workspace." Neither retries on its own.

CLI equivalent: `openshell secret list`, `openshell secret get <name>`.

## Create a secret

1. Select one workspace in the top bar.
2. On the **Secrets** page, click **New secret**.
3. Fill in the fields below.
4. Click **Create secret**. It stays disabled until you choose how the secret may be used.

| Field | What it does | Example |
|---|---|---|
| **Name** | Lowercase letters, digits and `-` (a DNS label, up to 63 characters). Cannot be changed later | `oauth-client` |
| **Description** | Optional, up to 1024 bytes | `Acme OAuth client` |
| **Labels** | Optional key and value pairs | `team` = `platform` |
| **Use** | Required, no default: **Use for provider refresh** or **Reveal-only (CLI use; the WebUI cannot use it)** | |
| Endpoints | With **Use for provider refresh**: 1 to 16 token endpoints, each up to 2048 bytes | `https://auth.example.com/oauth/token` |
| **Value** | The secret value, up to 8192 bytes | |

Endpoints must be `https` URLs with a host, or `http` only for `localhost`, `127.0.0.1` or
`[::1]`. They may not contain user info, a query (`?`) or a fragment (`#`), and a literal `^`
in the path is refused (`%5E` is accepted). The WebUI checks this early; the gateway has the
final say.

A **reveal-only** secret cannot be used for provider refresh, and the WebUI cannot show it.
Only an operator can reveal it (an operator-only gateway call) or add allowed endpoints later
with `openshell secret update-endpoints`.

### The value

Type the value into the password field, or click **Load from file** for multi-line values such
as PEM keys or JSON:

- The file must be UTF-8 text of 1 to 8192 bytes. Larger or empty files are refused before they
  are read; other encodings are refused with "The file is not valid UTF-8 text."
- Choosing a file clears anything you typed. If the file is refused, there is no value: the
  dialog cannot be submitted until you type a value or load another file.
- The content is kept byte for byte, including a leading BOM, whitespace and trailing newlines.
  Nothing is trimmed.
- The WebUI shows only "Loaded <file name> (N bytes)" and **Clear**, never the content. The
  password field is disabled while a file is loaded, and **Create secret** waits until the file
  is read.

The value is taken out of the form when you submit, and the field is cleared after every
attempt, on cancel and on close. If the request fails, enter the value again.

CLI equivalent: `openshell secret create <name> --value-file <path>` (or `--value-env`),
with `--allowed-endpoint <url>` for refresh use, `--description` and `--label`.

## Edit details

Click the pencil icon of a secret. The dialog loads the current secret first (a skeleton shows
while it loads) and remembers its version.

- Change the **Description** or the **Labels**. A field you clear is cleared on the gateway; a
  field you leave as it was is not sent. **Save** stays disabled until something changed.
- **Name** and **Allowed refresh endpoints** are read-only: "Set at creation; change with the
  OpenShell CLI (operator only)."

If someone changed the secret since you opened the dialog, saving fails with "This secret
changed since you opened it. Close and reopen to edit the latest version."

CLI equivalent: `openshell secret update <name> --description … --label …`.

## Replace the value

Click the key icon of a secret, enter the new value (typed or **Load from file**, with the same
rules as above) and click **Replace value**. The old value is discarded. Providers that refresh
from this secret use the new value from their next refresh. The same stale-version message
applies.

CLI equivalent: `openshell secret update <name> --value-file <path>`.

## Delete a secret

Click the trash icon and confirm. The secret and its value are deleted; this cannot be undone.

When you confirm, the WebUI first reads the secret's metadata again (never its value). If it was
changed or recreated since the list was loaded (a different ID or resource version), nothing is
deleted and the dialog says "This secret was changed or recreated since the list was loaded.
Check it and delete again." The gateway's delete takes only a name, with no expected version, so
this narrows the race but does not close it: a change between that read and the delete still
deletes the newer secret.

The gateway refuses to delete a secret that a provider refresh configuration still uses. The
dialog then says "This secret is used by a provider refresh configuration. Remove or replace
those references before deleting it."

CLI equivalent: `openshell secret delete <name>`.

## What the WebUI cannot do

- Show or reveal a secret value. Revealing is an operator-only gateway call that the WebUI
  never makes.
- Change a secret's allowed refresh endpoints. That is operator-only:
  `openshell secret update-endpoints` with an operator mTLS certificate, on a gateway with
  endpoint updates enabled.

Error texts for secret writes are fixed sentences on purpose: a gateway error could quote the
value, so the WebUI never shows the gateway's own message for these calls.

## Related

- [Providers and profiles](providers-and-profiles.md#credential-refresh-and-rotation): using a
  secret as refresh material
- [Security](security.md)
- [Templates](templates.md)
