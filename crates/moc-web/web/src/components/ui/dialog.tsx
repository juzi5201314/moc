"use client"

import * as React from "react"
import { cn } from "@/lib/utils"
import { XIcon } from "lucide-react"
import { Dialog as DialogPrimitive } from "radix-ui"

import { Button } from "@/components/ui/button"

const DialogStateContext = React.createContext<{ open: boolean; modal: boolean }>({
  open: false,
  modal: true,
})

// 跨弹窗共享的底景模糊引用计数，避免嵌套弹窗关闭内层时提前清除底景模糊。
let modalBackdropCount = 0

function useModalBackdropBlur(active: boolean) {
  React.useLayoutEffect(() => {
    if (!active) return
    modalBackdropCount += 1
    if (modalBackdropCount === 1) {
      document.documentElement.dataset.modalBackdrop = "true"
    }
    return () => {
      modalBackdropCount = Math.max(0, modalBackdropCount - 1)
      if (modalBackdropCount === 0) {
        delete document.documentElement.dataset.modalBackdrop
      }
    }
  }, [active])
}

function Dialog({
  open,
  defaultOpen = false,
  onOpenChange,
  modal = true,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Root>) {
  const [uncontrolledOpen, setUncontrolledOpen] = React.useState(defaultOpen)
  const isOpen = open ?? uncontrolledOpen
  const handleOpenChange = React.useCallback(
    (next: boolean) => {
      if (open === undefined) setUncontrolledOpen(next)
      onOpenChange?.(next)
    },
    [open, onOpenChange]
  )
  const state = React.useMemo(() => ({ open: isOpen, modal }), [isOpen, modal])

  return (
    <DialogStateContext.Provider value={state}>
      <DialogPrimitive.Root
        data-slot="dialog"
        open={open}
        defaultOpen={defaultOpen}
        onOpenChange={handleOpenChange}
        modal={modal}
        {...props}
      />
    </DialogStateContext.Provider>
  )
}

function DialogTrigger({
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Trigger>) {
  return <DialogPrimitive.Trigger data-slot="dialog-trigger" {...props} />
}

function DialogPortal({
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Portal>) {
  return <DialogPrimitive.Portal data-slot="dialog-portal" {...props} />
}

function DialogClose({
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Close>) {
  return <DialogPrimitive.Close data-slot="dialog-close" {...props} />
}

function DialogOverlay({
  className,
  style,
  ...props
}: React.ComponentProps<"div">) {
  const { open, modal } = React.useContext(DialogStateContext)
  useModalBackdropBlur(modal && open)
  if (!modal) return null

  return (
    // 绕过 Radix Overlay 内置的 react-remove-scroll：应用根容器已锁定 overflow:hidden，
    // 直接渲染遮罩配合弹窗内 overscroll-contain 即可锁住底景且不再注册全局 non-passive wheel 监听。
    <div
      data-slot="dialog-overlay"
      data-state={open ? "open" : "closed"}
      style={{ pointerEvents: "auto", ...style }}
      className={cn(
        "fixed inset-0 z-50 overscroll-none bg-black/40 ease-[var(--ease-out-expo)] data-[state=closed]:animate-out data-[state=closed]:animation-duration-150 data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:animation-duration-200 data-[state=open]:fade-in-0",
        className
      )}
      {...props}
    />
  )
}

function DialogContent({
  className,
  children,
  showCloseButton = true,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Content> & {
  showCloseButton?: boolean
}) {
  const { modal } = React.useContext(DialogStateContext)
  return (
    <DialogPortal data-slot="dialog-portal">
      {modal && <DialogOverlay />}
      <DialogPrimitive.Content
        data-slot="dialog-content"
        className={cn(
          "fixed inset-0 z-50 m-auto grid h-fit w-full max-w-[calc(100%-2rem)] gap-4 overscroll-contain rounded-2xl bg-popover p-6 shadow-[var(--elevation-dialog)] ease-[var(--ease-out-expo)] outline-none data-[state=closed]:animate-out data-[state=closed]:animation-duration-150 data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-[0.975] data-[state=closed]:slide-out-to-bottom-1 data-[state=open]:animate-in data-[state=open]:animation-duration-200 data-[state=open]:fade-in-0 data-[state=open]:zoom-in-[0.975] data-[state=open]:slide-in-from-bottom-1 sm:max-w-lg",
          className
        )}
        {...props}
      >
        {children}
        {showCloseButton && (
          <DialogPrimitive.Close
            data-slot="dialog-close"
            className="absolute top-4 right-4 flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors outline-none hover:bg-accent hover:text-foreground focus-visible:bg-accent focus-visible:text-foreground disabled:pointer-events-none max-md:size-8 pointer-coarse:size-8 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4"
          >
            <XIcon />
            <span className="sr-only">Close</span>
          </DialogPrimitive.Close>
        )}
      </DialogPrimitive.Content>
    </DialogPortal>
  )
}

function DialogHeader({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="dialog-header"
      className={cn("flex flex-col gap-2 text-left", className)}
      {...props}
    />
  )
}

function DialogFooter({
  className,
  showCloseButton = false,
  children,
  ...props
}: React.ComponentProps<"div"> & {
  showCloseButton?: boolean
}) {
  return (
    <div
      data-slot="dialog-footer"
      className={cn(
        "flex flex-col-reverse gap-2 sm:flex-row sm:justify-end",
        className
      )}
      {...props}
    >
      {children}
      {showCloseButton && (
        <DialogPrimitive.Close asChild>
          <Button variant="ghost">Close</Button>
        </DialogPrimitive.Close>
      )}
    </div>
  )
}

function DialogTitle({
  className,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Title>) {
  return (
    <DialogPrimitive.Title
      data-slot="dialog-title"
      className={cn("text-heading font-semibold", className)}
      {...props}
    />
  )
}

function DialogDescription({
  className,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Description>) {
  return (
    <DialogPrimitive.Description
      data-slot="dialog-description"
      className={cn("text-ui text-muted-foreground", className)}
      {...props}
    />
  )
}

export {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogOverlay,
  DialogPortal,
  DialogTitle,
  DialogTrigger,
  useModalBackdropBlur,
}
