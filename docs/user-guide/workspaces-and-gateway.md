# Workspaces and gateway

This page covers workspaces (create, delete, members and roles), the **All workspaces** view,
adding and removing gateways, and the **Gateway** page. It is for people who administer a gateway or need to know who they
are on it.

## Workspaces

A workspace is an isolation boundary inside a gateway. Sandboxes, providers, templates and
services belong to one workspace. Every gateway has a `default` workspace.

Pick the workspace in the top bar. Every page then shows that workspace only.

### The All workspaces view

Select **All workspaces** at the bottom of the workspace menu to list resources across every
workspace you can access.

- Lists such as **Sandboxes** and **Providers** gain a **Workspace** column.
- **Provider profiles** are per workspace, so that page asks you to pick one.
- Creating needs one workspace. **New provider**, **Import profile** and new templates are
  disabled with a hint. **New sandbox** asks you to pick a **Workspace**.
- The gateway allows this view only for platform admins. Other users get a permission error
  from the gateway.

CLI equivalent: `--all-workspaces` on list commands.

### Roles

The gateway, not the WebUI, enforces roles. The WebUI acts as the identity in your CLI
credentials and can do only what that identity may do.

| Role | Comes from | Can |
|---|---|---|
| Platform admin | The OIDC admin role | Everything, in every workspace, without being a member |
| Workspace admin | An `Admin` membership | Manage providers, profiles, policies, settings and members of that workspace |
| Workspace user | A `User` membership | Create and use sandboxes and services, read providers |

> [!NOTE]
> A local gateway without OIDC role configuration treats every authenticated user as a
> platform admin.

See Workspaces in the [OpenShell documentation](https://docs.nvidia.com/openshell/latest/)
for the full permission table.

### Create a workspace

1. Go to **Workspaces** and select **New workspace**.
2. Enter a **Name**, for example `team-a`, and optional **Labels**.
3. Select **Create workspace**.

On gateways with OIDC, this needs the platform admin role.

CLI equivalent: `openshell workspace create --name <name>`.

### Delete a workspace

Open the workspace's menu, select **Delete** and type its name to confirm. The `default`
workspace cannot be deleted. The gateway refuses while the workspace still has sandboxes,
providers or other resources. You cannot undo this.

CLI equivalent: `openshell workspace delete <name>`.

**Switch to it** in the same menu makes that workspace the current one.

### Manage members

Select a workspace row. **Members of `<name>`** below lists each **Subject**, **Role** and
when it was **Added**.

- **Add member**: enter the **Principal subject** and pick a **Role** (**User** or **Admin**).
  The subject is the OIDC subject or mTLS identity shown under **Your identity** on the
  **Gateway** page.
- **Change role**: the gateway has no role update, so the WebUI removes the membership and adds
  it again with the new role. If the new one is refused, it restores the old one.
- **Remove**: the member loses access to the workspace.

Only a platform admin can grant the `Admin` role. Platform admins can use every workspace
without being listed.

CLI equivalent: `openshell workspace member add|remove|list`.

## Manage gateways

The **Gateways** section of the **Overview** page lists every gateway registered in the
OpenShell CLI on this machine (`~/.config/openshell/gateways/`). From there, and from the
gateway switcher at the top of the sidebar, you can add, remove and set the CLI default. The
WebUI writes the same files the CLI writes, so `openshell gateway list` sees the change at once.

### Add a gateway

Select **Add gateway** above the gateways table, or **Add gateway…** in the gateway switcher.

| Field | What to enter |
|---|---|
| **Endpoint** | `http://host:port` or `https://host:port`. Without a scheme, `https://` is assumed. No user name, password, path, query or fragment. |
| **Authentication** | **Plaintext (http://)**, **mTLS (local certificates)** or **OIDC** |
| **Name** | Optional. Without one, the name is `openshell` for an endpoint on this machine (`localhost`, `127.x.x.x`, `[::1]`), else the host. Letters, digits, `.`, `-` and `_`, at most 64 characters. |
| **Make it the CLI's active gateway** | On by default, as `openshell gateway add` does |

The modes:

- **Plaintext** needs an `http://` endpoint.
- **mTLS** needs an `https://` endpoint. It imports the client certificates a locally installed
  gateway package provisions, from `$OPENSHELL_LOCAL_TLS_DIR`, else
  `$XDG_STATE_HOME/openshell/tls` or `~/.local/state/openshell/tls` (on macOS also the Homebrew
  `var/openshell/tls` directories): `ca.crt`, `client/tls.crt` and `client/tls.key`, all
  non-empty. Certificates already in the gateway's `mtls/` directory work too. Without either,
  the add fails with **mTLS certificates were not found**, and nothing is left behind. This is
  CLI `openshell gateway add --local`.
- **OIDC** needs an `https://` endpoint and the **Issuer** (`https://`, or `http://` to this
  machine). **Client ID** defaults to `openshell-cli`; **Audience** and **Scopes** are optional.
  After the add, log in with `openshell gateway login <name>`.

After the add, the WebUI asks the gateway for its health once (5 seconds). If it does not
answer, the gateway is still added, with the warning **the gateway did not answer a health
check; it was added anyway**. A name that already exists is refused: remove it first.

A failed add is undone. If undoing it fails too, the WebUI reports **the gateway was not added,
and undoing the failed add did not fully succeed**: check `~/.config/openshell/gateways/<name>/`
for files left behind. The WebUI's log names the cause.

Not supported here: `ssh://` remote gateways and Cloudflare edge gateways. Register them with
`openshell gateway add` in a terminal. They need an SSH session or a browser flow that only the
CLI runs.

CLI equivalent: `openshell gateway add <endpoint> [--local] [--oidc-issuer <url>] [--name <name>]`.

### Remove a gateway

Open the row menu (**…**) in the gateways table and select **Remove…**, then type the
gateway's name. This deletes what `openshell gateway remove` deletes: the gateway's metadata and
its stored sign-in tokens. If it was the CLI's active gateway, `active_gateway` is cleared. A
browser login in progress for it is cancelled. The gateway service itself keeps running.

The mTLS certificates are kept in `~/.config/openshell/gateways/<name>/mtls/`, and so is any
other file in the gateway's directory. The directory itself is deleted only when nothing is left
in it. If you add a gateway with the same name in **mTLS** mode, it uses the kept certificates,
unless a locally installed gateway package provides its own: those replace them, as with
`openshell gateway add --local`. Delete the directory yourself if you no longer need the
certificates.

If the WebUI reports **the gateway was removed, but some of its files could not be deleted**,
the gateway is no longer registered, but a stored token may be left. Delete `oidc_token.json`,
`oidc_login_prompt_required`, `edge_token` and `cf_token` in that directory, if present. Until
then the WebUI refuses to add a gateway with the same name, so a new gateway never uses an old
one's token. `openshell gateway add` in a terminal does not check this.

If the removed gateway was selected in the WebUI, the WebUI switches to the CLI's active
gateway, or the first one.

CLI equivalent: `openshell gateway remove <name>`.

### Set as CLI default

**Set as CLI default** in the row menu makes the gateway the CLI's active one (it writes
`active_gateway`). It does not change which gateway the WebUI shows: that choice is a browser
preference. If `OPENSHELL_GATEWAY` is set to another gateway, it still overrides the CLI
default, and the WebUI says so.

CLI equivalent: `openshell gateway select <name>`.

### When the CLI registry is read-only

In the Docker image the registry is mounted read-only, and a config directory that is (or
contains) a symbolic link is never written. Then the dialogs do not change anything: they show
the matching `openshell gateway add`, `openshell gateway remove` or `openshell gateway select`
command with a copy button, to run on the host. `openshell gateway add` always makes the new
gateway the CLI's active one, so the **Make it the CLI's active gateway** choice is not offered
there. With `--read-only` the actions are disabled.

## The Gateway page

**Gateway** (under **Administration**) shows the gateway selected in the top bar. Its tabs are
**Overview**, **Settings**, **Service log** and **Audit log**.

### Overview

| Section | Shows |
|---|---|
| **Connection** | **Endpoint**, **Auth mode** (`mtls`, `oidc` or `plaintext`), **Location** (**This machine** or **Remote**), **OIDC issuer**, **Active in CLI**, **Health** and **Version** |
| **Your identity** | Who the gateway thinks you are: **Subject**, **Name**, **Identity provider**, **Roles** and **Scopes** |
| **Compute drivers** | Each **Driver**, its **Version**, and what it **Supports** (CPU limits, memory limits, GPUs) |
| **Extensions** | Extensions negotiated at gateway startup, with **Kind**, **Version** and **Capabilities** |

**Gateway info as JSON** at the bottom shows the raw response.

CLI equivalent: `openshell status` and `openshell gateway info`.

### Global settings

**Settings** lists gateway-wide runtime settings. They apply to every sandbox unless the
sandbox sets its own value.

- Select the pencil icon, pick the **Type** (**Boolean**, **Integer** or **Text**), enter the
  value and select **Save**.
- Select the trash icon to clear a value. The setting returns to its default for every sandbox
  that does not set it.

Changing global settings needs the platform admin role. To set a value for one sandbox, use
its **Policy** tab (see [Policies and proposals](policies-and-proposals.md#change-a-setting)).

CLI equivalent: `openshell settings set --global --key <key> --value <value>` and
`openshell settings delete --global --key <key>`.

### Service log

The local gateway's own log, for gateways on this machine only. See
[Logs](logs.md#gateway-service-log).

### Audit log

**Audit log** lists the last 500 write actions made through this WebUI, newest first: **Time**,
**Gateway**, **Workspace**, **Action** (the gateway method), **Target** and **Result**. Failed
actions show the error. Use **Filter actions** to search.

The log covers every gateway, not just the selected one. It records what was acted on, never
credentials or request bodies. The file path shows at the right of the toolbar. See
[Security](security.md#audit-log) and [Configuration](configuration.md).

> [!NOTE]
> The audit log only records actions taken through this WebUI. Changes made with the CLI or
> by other clients do not appear here.

## Related

- [Concepts](concepts.md)
- [Logs](logs.md)
- [Security](security.md)
- [Configuration](configuration.md)
