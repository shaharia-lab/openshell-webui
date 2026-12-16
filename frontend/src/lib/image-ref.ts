/**
 * OCI distribution image references (`[registry[:port]/]path[:tag][@digest]`).
 * The check is never stricter than the gateway: when unsure, accept and let
 * the gateway decide. It only keeps obvious typos from being sent.
 */

const DOMAIN_COMPONENT = '(?:[A-Za-z0-9]|[A-Za-z0-9][A-Za-z0-9-]*[A-Za-z0-9])'
const HOST = new RegExp(
  `^(?:${DOMAIN_COMPONENT}(?:\\.${DOMAIN_COMPONENT})*|\\[[0-9A-Fa-f:.]+\\])(?::[0-9]+)?$`,
)
const PATH_COMPONENT = /^[a-z0-9]+(?:(?:[._]|__|-+)[a-z0-9]+)*$/
const TAG = /^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$/
const DIGEST = /^[A-Za-z][A-Za-z0-9]*(?:[-_+.][A-Za-z][A-Za-z0-9]*)*:[0-9a-fA-F]{32,}$/
const NAME_MAX = 255

/**
 * A first path component is a registry with a '.', a ':', brackets, as
 * localhost, or with an uppercase letter (as in distribution/reference).
 */
const isRegistry = (c: string) =>
  c.includes('.') ||
  c.includes(':') ||
  c.startsWith('[') ||
  c === 'localhost' ||
  c !== c.toLowerCase()

export function isValidImageRef(ref: string): boolean {
  if (!ref || /\s/.test(ref)) return false
  let rest = ref
  const at = rest.indexOf('@')
  if (at >= 0) {
    if (!DIGEST.test(rest.slice(at + 1))) return false
    rest = rest.slice(0, at)
  }
  const colon = rest.lastIndexOf(':')
  if (colon > rest.lastIndexOf('/') && colon > rest.lastIndexOf(']')) {
    if (!TAG.test(rest.slice(colon + 1))) return false
    rest = rest.slice(0, colon)
  }
  if (!rest || rest.length > NAME_MAX) return false
  const parts = rest.split('/')
  if (parts.length > 1 && isRegistry(parts[0])) {
    if (!HOST.test(parts.shift()!)) return false
  }
  return parts.every((p) => PATH_COMPONENT.test(p))
}
