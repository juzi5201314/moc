import * as React from "react"
import { cn } from "@/lib/utils"

function Textarea({ className, ...props }: React.ComponentProps<"textarea">) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(
        "flex field-sizing-content min-h-16 w-full rounded-lg border-0 bg-accent/65 px-3 py-2 text-ui text-foreground transition-colors outline-none placeholder:text-text-tertiary hover:bg-accent focus-visible:bg-accent disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:bg-destructive/10 aria-invalid:text-destructive",
        className
      )}
      {...props}
    />
  )
}

export { Textarea }
