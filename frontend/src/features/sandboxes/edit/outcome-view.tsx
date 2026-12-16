import type { ReactNode } from 'react'

import type { OutcomeState } from './use-update-outcome'
import { toMap, type EditBaseline, type StrMap, type UpdateBody } from './update-request'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { DialogClose, DialogFooter } from '@/components/ui/dialog'
import { Spinner } from '@/components/ui/spinner'
import { phaseLabel } from '@/lib/sandbox'
import { UNSUPPORTED_REASON } from '@/lib/unsupported'

const PENDING_TEXT =
  'The gateway is still applying an update to this sandbox. It completes or recovers accepted updates automatically; Start, Stop and Edit stay disabled until then. To inspect it, use the OpenShell CLI.'
const DESIRED_TEXT =
  'The sandbox now has the values you submitted, but the gateway has not confirmed that this request set them; another client may have. Check outcome asks the gateway about this request.'
const NOT_OBSERVED_TEXT =
  'The WebUI cannot tell whether this update was or will be applied. Check outcome asks the gateway about this request.'
const UNCONFIRMABLE_TEXT =
  "The gateway can no longer confirm the result of this update. Compare the sandbox's current values below with what you submitted; if you still want the change, start a new edit."
const REPLACED_TEXT =
  'This sandbox was deleted and recreated. The earlier update does not apply to it. Close and open Edit again to edit the new sandbox.'

interface OutcomeViewProps {
  state: Exclude<OutcomeState, { kind: 'editing' }>
  onCheckOutcome: () => void
  onStartNewEdit: () => void
  /** Start the sandbox with this id. */
  onStartNow: (id: string) => void
}

/** Everything the Edit dialog shows after Save, other than the form itself. */
export function OutcomeView({
  state,
  onCheckOutcome,
  onStartNewEdit,
  onStartNow,
}: OutcomeViewProps) {
  let body: ReactNode
  let action: ReactNode = null
  switch (state.kind) {
    case 'submitting':
    case 'checking':
      body = (
        <p role="status" className="flex items-center gap-2 text-sm">
          <Spinner /> Waiting for the gateway…
        </p>
      )
      break
    case 'unsupported':
      body = <Message>{UNSUPPORTED_REASON.update}</Message>
      break
    case 'replaced':
      body = <Message>{REPLACED_TEXT}</Message>
      break
    case 'unresolved':
      body = (
        <Message>
          {state.observation === 'pending'
            ? PENDING_TEXT
            : state.observation === 'desired-observed'
              ? DESIRED_TEXT
              : `${state.errorText ?? 'The WebUI could not confirm the result of the update.'} ${NOT_OBSERVED_TEXT}`}
        </Message>
      )
      action = (
        <Button type="button" disabled={!state.canCheck} onClick={onCheckOutcome}>
          Check outcome
        </Button>
      )
      break
    case 'unconfirmable':
      body = (
        <div className="space-y-3">
          <Message>{UNCONFIRMABLE_TEXT}</Message>
          {state.errorText && <Message>{state.errorText}</Message>}
          {state.submitted && <Comparison submitted={state.submitted} current={state.current} />}
        </div>
      )
      action = (
        <Button type="button" onClick={onStartNewEdit}>
          Start a new edit
        </Button>
      )
      break
    case 'confirmed': {
      const { phase } = state
      if (state.pending) body = <Message>{`Saved. ${PENDING_TEXT}`}</Message>
      else if (phase === 'SANDBOX_PHASE_STOPPED') {
        body = <Message>Saved. The sandbox is still stopped.</Message>
        action = (
          <Button type="button" onClick={() => onStartNow(state.id)}>
            Start now
          </Button>
        )
      } else if (phase === 'SANDBOX_PHASE_SUSPENDED') {
        body = (
          <Message>
            Saved. The sandbox is Suspended. Use Resume or Start on the sandbox page.
          </Message>
        )
      } else body = <Message>{`Saved. The sandbox is ${phaseLabel(phase)}.`}</Message>
      break
    }
  }
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-4">{body}</div>
      <DialogFooter className="m-0 rounded-b-xl sm:items-center">
        <DialogClose render={<Button type="button" variant="outline" />}>Close</DialogClose>
        {action}
      </DialogFooter>
    </div>
  )
}

function Message({ children }: { children: ReactNode }) {
  return (
    <Alert>
      <AlertDescription>{children}</AlertDescription>
    </Alert>
  )
}

const MASK = '••••••'

const mapText = (m: StrMap, mask: boolean) =>
  m.size ? [...m].map(([k, v]) => `${k}=${mask ? MASK : v}`).join(', ') : '(none)'

/** Submitted fields next to the sandbox's current values; environment values masked. */
function Comparison({ submitted, current }: { submitted: UpdateBody; current?: EditBaseline }) {
  const rows: [string, string, string][] = []
  const now = (f: (b: EditBaseline) => string) => (current ? f(current) : 'unknown')
  if (submitted.image !== undefined) rows.push(['Image', submitted.image, now((c) => c.image)])
  if (submitted.command !== undefined)
    rows.push([
      'Command',
      (submitted.command.argv ?? []).join(' ') || '(image default)',
      now((c) => c.command.join(' ') || '(image default)'),
    ])
  if (submitted.environment !== undefined)
    rows.push([
      'Environment',
      mapText(toMap(submitted.environment.values), true),
      now((c) => mapText(c.environment, true)),
    ])
  if (submitted.labels !== undefined)
    rows.push([
      'Labels',
      mapText(toMap(submitted.labels.values), false),
      now((c) => mapText(c.labels, false)),
    ])
  if (submitted.annotations !== undefined)
    rows.push([
      'Annotations',
      mapText(toMap(submitted.annotations.values), false),
      now((c) => mapText(c.annotations, false)),
    ])
  return (
    <table className="w-full text-left text-xs">
      <thead>
        <tr className="text-muted-foreground">
          <th className="py-1 pr-2 font-medium">Field</th>
          <th className="py-1 pr-2 font-medium">Submitted</th>
          <th className="py-1 font-medium">Current</th>
        </tr>
      </thead>
      <tbody className="font-mono">
        {rows.map(([field, mine, cur]) => (
          <tr key={field} className="align-top">
            <td className="py-1 pr-2 font-sans">{field}</td>
            <td className="py-1 pr-2 break-all">{mine}</td>
            <td className="py-1 break-all">{cur}</td>
          </tr>
        ))}
      </tbody>
    </table>
  )
}
