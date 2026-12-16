import { ArrowDownIcon, ArrowUpIcon, PlusIcon, XIcon } from 'lucide-react'
import {
  Controller,
  useFieldArray,
  useWatch,
  type ArrayPath,
  type Control,
  type FieldArray,
  type FieldPath,
  type FieldValues,
} from 'react-hook-form'

import { Button } from '@/components/ui/button'
import { Textarea } from '@/components/ui/textarea'

interface ArgvEditorProps<T extends FieldValues> {
  control: Control<T>
  /** Path of an array of `{ value }` rows, one per argument. */
  name: ArrayPath<T>
  disabled?: boolean
}

/**
 * One text box per command argument. Values are sent verbatim (newlines,
 * quotes, backslashes, empty strings); nothing is parsed like a shell would.
 */
export function ArgvEditor<T extends FieldValues>({ control, name, disabled }: ArgvEditorProps<T>) {
  const { fields, append, remove, move } = useFieldArray({ control, name })
  const argv = (useWatch({ control, name: name as FieldPath<T> }) ?? []) as { value: string }[]

  return (
    <div className="space-y-2">
      {fields.map((f, i) => (
        <div key={f.id} className="flex items-start gap-2">
          <Controller
            control={control}
            name={`${name}.${i}.value` as FieldPath<T>}
            render={({ field }) => (
              <Textarea
                {...field}
                aria-label={`Argument ${i + 1}`}
                rows={1}
                disabled={disabled}
                spellCheck={false}
                autoComplete="off"
                className="min-h-8 font-mono text-xs"
              />
            )}
          />
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={`Move argument ${i + 1} up`}
            disabled={disabled || i === 0}
            onClick={() => move(i, i - 1)}
          >
            <ArrowUpIcon />
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={`Move argument ${i + 1} down`}
            disabled={disabled || i === fields.length - 1}
            onClick={() => move(i, i + 1)}
          >
            <ArrowDownIcon />
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={`Remove argument ${i + 1}`}
            disabled={disabled}
            onClick={() => remove(i)}
          >
            <XIcon />
          </Button>
        </div>
      ))}
      <Button
        type="button"
        variant="outline"
        size="xs"
        disabled={disabled}
        onClick={() => append({ value: '' } as FieldArray<T, ArrayPath<T>>)}
      >
        <PlusIcon /> Add argument
      </Button>
      <p className="font-mono text-xs break-all text-muted-foreground">
        {argv.length ? (
          <>
            <span className="sr-only">Preview: </span>
            {argv.map((a) => a.value).join(' ')}
          </>
        ) : (
          "No arguments: the image's default command runs."
        )}
      </p>
    </div>
  )
}
