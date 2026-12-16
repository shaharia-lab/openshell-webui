import { z } from 'zod'

export interface MountRow {
  /** Absolute path on the machine running the WebUI. */
  source: string
  /** Absolute path inside the sandbox, under /sandbox/. */
  target: string
  readOnly: boolean
  /** True while the target still follows the source's folder name. */
  autoTarget: boolean
}

export const MOUNT_DRIVERS = ['vm', 'docker', 'podman'] as const

const TARGET_ROOT = '/sandbox/'

export function defaultTarget(source: string): string {
  const base = source.split('/').filter(Boolean).pop() ?? ''
  return `${TARGET_ROOT}${base}`
}

export const mountLimit = (driver: string): number => (driver === 'vm' ? 3 : 10)

export function mountsAllowed(o: {
  local: boolean
  hasRoots: boolean
  template: string
  driver: string | undefined
  gpu: boolean
}): boolean {
  if (!o.local || !o.hasRoots || o.template) return false
  if (o.driver === undefined) return false
  if (!(MOUNT_DRIVERS as readonly string[]).includes(o.driver)) return false
  return !(o.driver === 'vm' && o.gpu)
}

const stripSlash = (t: string) => (t.endsWith('/') ? t.slice(0, -1) : t)

// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f]/

/** Why a target is invalid, or null. Mirrors the backend's rules. */
function targetError(target: string): string | null {
  if (!target.startsWith(TARGET_ROOT) || target === '/sandbox')
    return 'Target must be a path under /sandbox/.'
  if (CONTROL.test(target)) return 'Target must not contain control characters.'
  const rest = stripSlash(target.slice(TARGET_ROOT.length))
  if (!rest) return 'Target must be a path under /sandbox/.'
  if (rest.split('/').some((s) => s === '' || s === '.' || s === '..'))
    return 'Target must not contain empty, . or .. segments.'
  return null
}

export const mountRowsSchema = z
  .array(
    z.object({
      source: z.string(),
      target: z.string(),
      readOnly: z.boolean(),
      autoTarget: z.boolean(),
    }),
  )
  .superRefine((rows, ctx) => {
    const targets: string[] = []
    rows.forEach((r, i) => {
      if (!r.source.trim())
        ctx.addIssue({ code: 'custom', message: 'Pick a source folder.', path: [i, 'source'] })
      const err = targetError(r.target)
      if (err) {
        ctx.addIssue({ code: 'custom', message: err, path: [i, 'target'] })
        return
      }
      const t = stripSlash(r.target)
      const clash = targets.find((o) => o === t || t.startsWith(`${o}/`) || o.startsWith(`${t}/`))
      if (clash !== undefined)
        ctx.addIssue({
          code: 'custom',
          message:
            clash === t
              ? `${t} is used twice.`
              : `${t} overlaps ${clash}; targets cannot be nested.`,
          path: [i, 'target'],
        })
      targets.push(t)
    })
  })

/** The template driver_config for the rows, keyed by driver; undefined without rows. */
export function mountsDriverConfig(
  driver: string,
  rows: MountRow[],
): Record<string, unknown> | undefined {
  if (!rows.length) return undefined
  return {
    [driver]: {
      mounts: rows.map((r) => ({
        type: 'bind',
        source: r.source,
        // The gateway rejects empty path segments, so /sandbox/a/ goes as /sandbox/a.
        target: stripSlash(r.target),
        read_only: r.readOnly,
      })),
    },
  }
}

const restart = 'in `gateway.toml`, then restart the gateway.'

/**
 * A hint naming the gateway setting behind a CreateSandbox error about mounts,
 * or null. No upstream error strings are pinned here, so it matches loosely on
 * the setting names.
 */
export function mountErrorHint(message: string, driver: string): string | null {
  const m = message.toLowerCase()
  const section = `[openshell.drivers.${driver || '<driver>'}]`
  if (m.includes('allow_driver_config'))
    return `If this is about the mounts: this gateway may not accept driver config, which mounts need. Set \`allow_driver_config = true\` under \`${section}\` ${restart}`
  if (m.includes('enable_bind_mounts') || m.includes('bind mount'))
    return `If this is about the mounts: this gateway may not allow bind mounts. Set \`enable_bind_mounts = true\` under \`${section}\` ${restart}`
  if (m.includes('admission'))
    return `If this is about the mounts: the gateway's resource admission may have rejected them. Set \`enabled = false\` under \`${section.slice(0, -1)}.resource_admission]\` ${restart} This turns off the gateway's resource admission checks for all clients, not only this WebUI.`
  return null
}
