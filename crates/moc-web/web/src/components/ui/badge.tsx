import * as React from "react"
import { cva, type VariantProps } from "class-variance-authority"
import { cn } from "@/lib/utils"
import { Slot } from "radix-ui"

const badgeVariants = cva(
  "inline-flex w-fit shrink-0 items-center justify-center gap-1 overflow-hidden rounded-md px-1.5 py-0.5 text-2xs font-medium whitespace-nowrap transition-colors outline-none [&>svg]:pointer-events-none [&>svg]:size-3",
  {
    variants: {
      variant: {
        default: "bg-primary text-primary-foreground [a&]:hover:bg-primary/90",
        secondary: "bg-accent text-muted-foreground [a&]:hover:bg-foreground/[0.09]",
        destructive: "bg-destructive/10 text-destructive [a&]:hover:bg-destructive/15",
        success: "bg-success/10 text-success [a&]:hover:bg-success/15",
        warn: "bg-warn/10 text-warn [a&]:hover:bg-warn/15",
        ghost: "text-muted-foreground [a&]:hover:bg-accent [a&]:hover:text-foreground",
        link: "text-brand underline-offset-4 [a&]:hover:underline",
        // 行内小徽标（「项目覆盖」「推荐」「默认」等）：品牌色淡底、方角、紧凑
        brand: "bg-brand/10 text-brand",
      },
    },
    defaultVariants: {
      variant: "default",
    },
  }
)

function Badge({
  className,
  variant = "default",
  asChild = false,
  ...props
}: React.ComponentProps<"span"> &
  VariantProps<typeof badgeVariants> & { asChild?: boolean }) {
  const Comp = asChild ? Slot.Root : "span"

  return (
    <Comp
      data-slot="badge"
      data-variant={variant}
      className={cn(badgeVariants({ variant }), className)}
      {...props}
    />
  )
}

export { Badge, badgeVariants }
