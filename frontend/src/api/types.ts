// Shapes of the WebUI's own endpoints. Gateway messages come from the
// generated proto types in src/gen (protojson with proto field names).

export interface Session {
  csrf_token: string
  read_only: boolean
  /** The WebUI can write the OpenShell CLI configuration (not a read-only mount). */
  registry_writable: boolean
  /** The OAuth redirect URI; null when browser sign-in is unavailable. */
  oauth_redirect_uri: string | null
}

/** `useSession()` data: the session plus camelCase views of the newer fields. */
export type SessionView = Session & { registryWritable: boolean; oauthRedirectUri: string | null }

/** `GET /api/oauth/flows/{id}`. */
export interface OAuthFlowState {
  status: 'pending' | 'completing' | 'succeeded' | 'failed' | 'expired' | 'cancelled'
  error?: string
}

/** The WebUI's own version, the local OpenShell CLI's, and the latest release. */
export interface About {
  version: string
  repository: string
  /** Absent when the openshell CLI is not on the WebUI's PATH. */
  openshell_cli_version?: string | null
  /** False when started with --no-update-check. */
  update_check: boolean
  latest_release?: { version: string; url: string } | null
  update_available: boolean
}

/** A gateway registered in the OpenShell CLI. */
export interface Gateway {
  name: string
  endpoint: string
  auth_mode: string
  is_remote: boolean
  remote_host?: string
  oidc_issuer?: string
  active: boolean
  local: boolean
}

/** An OpenShell-managed container on the local Docker engine. */
export interface Container {
  id: string
  name: string
  image: string
  state: string
  status: string
  sandbox: string
  /** Workspace of the sandbox (label openshell.ai/sandbox-namespace); empty on older backends. */
  workspace?: string
  role: string
  cpu?: string
  mem?: string
  memPerc?: string
  netIO?: string
  pids?: string
}

export interface GatewayLogLine {
  time: string
  level: string
  file: string
  msg: string
}

export interface GatewayLog {
  dir: string
  lines: GatewayLogLine[]
}

/** GET /api/diagnostics: the WebUI's `openshell doctor check`. */
export interface DockerDiagnostics {
  available: boolean
  version?: string
  docker_host?: string
  /** A fixed text; Docker's own stderr is never returned. */
  error?: string
}
export interface TokenDiagnostics {
  state: 'missing' | 'unreadable' | 'no_access_token' | 'expired' | 'valid'
  expires_at?: string
}
export interface GatewayDiagnostics {
  name: string
  auth_mode: string
  health: 'ok' | 'error'
  error?: string
  latency_ms?: number
  /** `null` unless the gateway uses OIDC. */
  oidc_token: TokenDiagnostics | null
  login_prompt_required: boolean
}
export interface Diagnostics {
  docker: DockerDiagnostics
  gateways: GatewayDiagnostics[]
}

/** GET /api/gw/{gw}/sandboxes/{name}/ssh-config: the CLI's `sandbox ssh-config`. */
export interface SshConfig {
  text: string
  /** Whether the WebUI found `openshell` on its PATH (the block names it). */
  cli_found: boolean
  /** The CLI command that prints the block on another machine. */
  cli_command: string
}

export interface AuditEntry {
  time: string
  gateway: string
  workspace?: string
  method: string
  target?: Record<string, string>
  result: string
  error?: string
}

export interface AuditLog {
  path: string
  entries: AuditEntry[]
}

/** Value the server puts in place of a secret field. Never send it back. */
export const REDACTED = '[redacted]'

/** Workspace selector value that lists every workspace the caller can see. */
export const ALL_WORKSPACES = '*'

/** One entry of a sandbox directory listing. */
export interface FileEntry {
  name: string
  type: 'file' | 'dir' | 'symlink' | 'other'
  size: number
  /** Unix seconds. */
  mtime: number
  /** Octal permission bits, e.g. "644". */
  mode: string
  owner: string
  link_target?: string
}

export interface FileListing {
  path: string
  entries: FileEntry[]
}
