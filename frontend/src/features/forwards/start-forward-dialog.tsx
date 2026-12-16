import { zodResolver } from '@hookform/resolvers/zod'
import { useForm } from 'react-hook-form'
import { z } from 'zod'

import { useStartForward } from '@/api/mutations'
import type { StartForwardBody } from '@/api/types'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { FormField } from '@/components/common/form-field'
import { SimpleSelect } from '@/components/common/simple-select'
import { Input } from '@/components/ui/input'
import { portSchema } from '@/lib/validation'

const HOSTS = ['127.0.0.1', '::1', 'localhost'] as const

const schema = z.object({
  port: portSchema,
  host: z.enum(HOSTS),
  local: z
    .string()
    .trim()
    .refine((v) => !v || (/^\d+$/.test(v) && Number(v) <= 65535), 'Local ports are 0 to 65535.'),
})
type Values = z.input<typeof schema>

interface StartForwardDialogProps {
  gw: string
  workspace: string
  sandbox: string
  open: boolean
  onOpenChange: (open: boolean) => void
}

/** Starts a port forward from 127.0.0.1 on the WebUI's machine to a port in the sandbox. */
export function StartForwardDialog({
  gw,
  workspace,
  sandbox,
  open,
  onOpenChange,
}: StartForwardDialogProps) {
  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      size="sm"
      title={`Forward a port of ${sandbox}`}
      description="Opens a local port that reaches a loopback port inside the sandbox, as `openshell forward service` does."
    >
      <StartForm
        gw={gw}
        workspace={workspace}
        sandbox={sandbox}
        onDone={() => onOpenChange(false)}
      />
    </FormDialog>
  )
}

function StartForm({
  gw,
  workspace,
  sandbox,
  onDone,
}: {
  gw: string
  workspace: string
  sandbox: string
  onDone: () => void
}) {
  const start = useStartForward()
  const { control, handleSubmit } = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: { port: '', host: '127.0.0.1', local: '' },
  })
  const submit = handleSubmit((v) => {
    const body: StartForwardBody = {
      kind: 'tcp',
      target_host: v.host,
      target_port: Number(v.port),
      ...(v.local.trim() ? { local_port: Number(v.local) } : {}),
    }
    start.mutate({ gw, ws: workspace, sandbox, body }, { onSuccess: onDone })
  })

  return (
    <DialogForm onSubmit={submit} submitLabel="Start" pending={start.isPending} error={start.error}>
      <div className="space-y-1 text-sm text-muted-foreground">
        <p>
          The forwarded port has no authentication of its own: any process on the machine running
          the WebUI can connect to it.
        </p>
        <p>
          127.0.0.1 is the machine running the WebUI, which may not be the machine running this
          browser.
        </p>
      </div>
      <div className="grid gap-4 sm:grid-cols-2">
        <FormField
          control={control}
          name="port"
          label="Port in the sandbox"
          render={({ field, id, invalid }) => (
            <Input
              {...field}
              value={field.value as string}
              id={id}
              aria-invalid={invalid || undefined}
              inputMode="numeric"
              placeholder="8080"
              autoComplete="off"
              autoFocus
            />
          )}
        />
        <FormField
          control={control}
          name="host"
          label="Host in the sandbox"
          render={({ field, id }) => (
            <SimpleSelect
              id={id}
              className="w-full"
              value={field.value}
              onValueChange={field.onChange}
              options={HOSTS.map((h) => ({ value: h, label: h }))}
            />
          )}
        />
      </div>
      <FormField
        control={control}
        name="local"
        label="Local port"
        description="Empty: any free port."
        render={({ field, id, invalid }) => (
          <Input
            {...field}
            id={id}
            aria-invalid={invalid || undefined}
            inputMode="numeric"
            placeholder="any"
            autoComplete="off"
          />
        )}
      />
    </DialogForm>
  )
}
