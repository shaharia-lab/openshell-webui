import { FolderOpenIcon, PlusIcon, XIcon } from 'lucide-react'
import { useState } from 'react'
import {
  useController,
  useFieldArray,
  type ArrayPath,
  type Control,
  type FieldArray,
  type FieldPath,
  type FieldValues,
} from 'react-hook-form'

import { FolderPickerDialog } from './folder-picker-dialog'
import { defaultTarget, type MountRow } from './mounts'
import { useConfirm } from '@/components/common/confirm-context'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { cn } from '@/lib/utils'

/** Host folders shared into the sandbox, one row per mount. */
export function MountsEditor<T extends FieldValues>({
  control,
  name,
  limit,
}: {
  control: Control<T>
  name: ArrayPath<T>
  limit: number
}) {
  const { fields, append, remove } = useFieldArray({ control, name })
  const [adding, setAdding] = useState(false)

  return (
    <div className="space-y-2">
      {fields.map((f, i) => (
        <MountRowFields
          key={f.id}
          id={f.id}
          control={control}
          prefix={`${name}.${i}`}
          onRemove={() => remove(i)}
        />
      ))}
      <Button
        type="button"
        variant="outline"
        size="xs"
        disabled={fields.length >= limit}
        onClick={() => setAdding(true)}
      >
        <PlusIcon /> Add mount
      </Button>
      <FolderPickerDialog
        open={adding}
        onOpenChange={setAdding}
        onSelect={(source) => {
          append({
            source,
            target: defaultTarget(source),
            readOnly: true,
            autoTarget: true,
          } satisfies MountRow as FieldArray<T, ArrayPath<T>>)
          setAdding(false)
        }}
      />
    </div>
  )
}

function MountRowFields<T extends FieldValues>({
  id,
  control,
  prefix,
  onRemove,
}: {
  id: string
  control: Control<T>
  prefix: string
  onRemove: () => void
}) {
  const field = (k: keyof MountRow) => `${prefix}.${k}` as FieldPath<T>
  const { field: source, fieldState: sourceState } = useController({
    control,
    name: field('source'),
  })
  const {
    field: { ref: targetRef, ...target },
    fieldState: targetState,
  } = useController({ control, name: field('target') })
  const { field: readOnly } = useController({ control, name: field('readOnly') })
  const { field: autoTarget } = useController({ control, name: field('autoTarget') })
  const [picking, setPicking] = useState(false)
  const confirm = useConfirm()

  const path = source.value as string
  const ro = readOnly.value as boolean
  const roId = `mount-${id}-ro`

  const pick = (folder: string) => {
    // Write access was confirmed for the old folder only; a new one starts read-only again.
    if (folder !== path) readOnly.onChange(true)
    source.onChange(folder)
    // A target the user typed stays; an auto-filled one follows the folder.
    if (autoTarget.value) target.onChange(defaultTarget(folder))
    setPicking(false)
  }

  return (
    <div className="space-y-1.5 rounded-md border p-2">
      <div className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-2">
        <div className="min-w-0">
          <p
            className={cn('truncate font-mono text-xs', !path && 'text-muted-foreground')}
            title={path}
          >
            {path || 'No folder picked'}
          </p>
          {sourceState.error && (
            <p className="text-xs text-destructive">{sourceState.error.message}</p>
          )}
        </div>
        <div className="flex items-center gap-1">
          <Button type="button" variant="outline" size="xs" onClick={() => setPicking(true)}>
            <FolderOpenIcon /> Browse…
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="Remove mount"
            onClick={onRemove}
          >
            <XIcon />
          </Button>
        </div>
      </div>
      <div className="grid grid-cols-[minmax(0,1fr)_auto] items-start gap-2">
        <div className="space-y-1">
          <Input
            aria-label="Target"
            name={target.name}
            ref={targetRef}
            value={target.value as string}
            onChange={(e) => {
              target.onChange(e.target.value)
              autoTarget.onChange(false)
            }}
            onBlur={target.onBlur}
            placeholder="/sandbox/project"
            className="font-mono text-xs"
            spellCheck={false}
            aria-invalid={targetState.invalid || undefined}
          />
          {targetState.error && (
            <p className="text-xs text-destructive">{targetState.error.message}</p>
          )}
        </div>
        <label htmlFor={roId} className="flex h-8 items-center gap-2 text-sm">
          <Checkbox
            id={roId}
            aria-label="Read-only"
            checked={ro}
            onCheckedChange={(checked) => {
              if (checked) return readOnly.onChange(true)
              confirm({
                title: `Let the sandbox change or delete files in ${path}?`,
                description:
                  'Anything running in the sandbox can then modify this folder on your machine.',
                confirmLabel: 'Make writable',
                destructive: true,
                onConfirm: () => readOnly.onChange(false),
              })
            }}
          />
          Read-only
        </label>
      </div>
      <p
        className={cn(
          'text-xs',
          ro ? 'text-muted-foreground' : 'text-amber-600 dark:text-amber-500',
        )}
      >
        {ro
          ? 'The sandbox can read every file in this folder.'
          : 'The sandbox can change or delete files in this folder.'}
      </p>
      <FolderPickerDialog open={picking} onOpenChange={setPicking} onSelect={pick} />
    </div>
  )
}
