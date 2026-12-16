import { useRef, useState } from 'react'
import { toast } from 'sonner'

import { secretErrorMessage, secretErrorText } from './errors'
import { SecretValueInput, type SecretValueHandle } from './secret-value-input'
import { replaceSecretValue } from './submit'
import { MAX_VALUE_BYTES, utf8Bytes } from './summary'
import { useFetchedVersion } from './use-fetched-version'
import { useValueSafeSubmit } from '@/api/value-safe'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { LoadingRows } from '@/components/common/query-view'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Field, FieldLabel } from '@/components/ui/field'

interface ReplaceValueDialogProps {
  gw: string
  ws: string
  /** The secret to replace the value of; null means closed. */
  name: string | null
  onOpenChange: (open: boolean) => void
}

export function ReplaceValueDialog({ gw, ws, name, onOpenChange }: ReplaceValueDialogProps) {
  return (
    <FormDialog
      open={name !== null}
      onOpenChange={onOpenChange}
      title={`Replace the value of ${name ?? ''}`}
      description="Enter the new value. The current one cannot be shown."
    >
      {name !== null && (
        <ReplaceValueForm gw={gw} ws={ws} name={name} onDone={() => onOpenChange(false)} />
      )}
    </FormDialog>
  )
}

function ReplaceValueForm(props: { gw: string; ws: string; name: string; onDone: () => void }) {
  const { gw, ws, name, onDone } = props
  const fetched = useFetchedVersion(gw, ws, name)
  const handle = useRef<SecretValueHandle>(null)
  const [blocked, setBlocked] = useState(false)
  const [valueError, setValueError] = useState<string | null>(null)
  const { run, pending, error } = useValueSafeSubmit(secretErrorText)

  const submit = async (e: React.FormEvent) => {
    e.preventDefault()
    if (!fetched.base || blocked) return
    const value = handle.current?.take() ?? ''
    if (!value) return setValueError('Enter a value.')
    if (utf8Bytes(value) > MAX_VALUE_BYTES)
      return setValueError(`The value must be at most ${MAX_VALUE_BYTES} bytes.`)
    setValueError(null)
    const version = fetched.base.version
    const ok = await run(
      (qc) => replaceSecretValue(qc, gw, ws, { name, value, expectedResourceVersion: version }),
      () => handle.current?.clear(),
    )
    if (ok) {
      toast.success(`The value of ${name} was replaced.`)
      onDone()
    }
  }

  return (
    <DialogForm
      onSubmit={(e) => void submit(e)}
      submitLabel="Replace value"
      pending={pending}
      error={error ?? (fetched.error ? secretErrorMessage(fetched.error) : null)}
      submitDisabled={!fetched.base || blocked}
    >
      <Alert>
        <AlertDescription>
          The old value is discarded. Providers that refresh from this secret use the new value from
          their next refresh.
        </AlertDescription>
      </Alert>
      {fetched.base ? (
        <>
          <Field data-invalid={valueError ? true : undefined}>
            <FieldLabel htmlFor="secret-new-value">New value</FieldLabel>
            <SecretValueInput
              id="secret-new-value"
              handleRef={handle}
              invalid={!!valueError}
              onBlockedChange={setBlocked}
            />
            {valueError && <p className="text-sm text-destructive">{valueError}</p>}
          </Field>
        </>
      ) : (
        !fetched.error && <LoadingRows rows={2} />
      )}
    </DialogForm>
  )
}
