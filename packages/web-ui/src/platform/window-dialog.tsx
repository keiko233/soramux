// SPDX-License-Identifier: AGPL-3.0-or-later

import { Dialog as DialogPrimitive } from "radix-ui";
import { X } from "lucide-react";
import { useState } from "react";
import { Button } from "../components/ui/button";
import { buildWebWindowUrl, type ResolvedWindowTarget } from "./window-spec";

interface WindowDialogProps {
  readonly target: ResolvedWindowTarget | undefined;
  readonly onClose: () => void;
}

function WindowFrame({ src, title }: { readonly src: string; readonly title: string }) {
  const [loaded, setLoaded] = useState(false);
  return (
    <div className="relative min-h-0 flex-1 bg-surface-base">
      {!loaded ? (
        <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-surface-base text-xs text-text-muted">
          Loading window…
        </div>
      ) : null}
      {/* oxlint-disable-next-line react/iframe-missing-sandbox -- trusted same-origin app route */}
      <iframe
        title={title}
        src={src}
        className="h-full w-full border-0 bg-surface-base"
        onLoad={() => setLoaded(true)}
      />
    </div>
  );
}

/**
 * Web-only child window host: renders the target route inside a Radix Dialog +
 * same-origin iframe so the child window manages its own TanStack Router,
 * QueryClient, and EventStream lifecycle just like a native desktop window.
 */
export function WindowDialog({ target, onClose }: WindowDialogProps) {
  const frameSrc = target ? buildWebWindowUrl(target.path) : undefined;

  return (
    <DialogPrimitive.Root
      open={target !== undefined}
      onOpenChange={(open) => {
        if (!open) {
          onClose();
        }
      }}
    >
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="fixed inset-0 z-40 bg-surface-base/80" />
        <DialogPrimitive.Content className="fixed left-1/2 top-1/2 z-50 flex h-[min(86vh,46rem)] w-[min(94vw,62rem)] -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden rounded-lg border border-border bg-surface-raised shadow-2xl focus-visible:outline-none">
          <header className="flex h-11 shrink-0 items-center justify-between gap-4 border-b border-border bg-surface-overlay px-4">
            <div className="min-w-0">
              <DialogPrimitive.Title className="truncate text-sm font-semibold text-text-primary">
                {target?.title ?? "Window"}
              </DialogPrimitive.Title>
              <DialogPrimitive.Description className="sr-only">
                {target?.description ?? "Hosted window"}
              </DialogPrimitive.Description>
            </div>
            <DialogPrimitive.Close asChild>
              <Button variant="ghost" size="sm" aria-label="Close window">
                <X className="size-4" />
              </Button>
            </DialogPrimitive.Close>
          </header>

          {frameSrc !== undefined && target !== undefined ? (
            <WindowFrame key={`${target.kind}:${frameSrc}`} src={frameSrc} title={target.title} />
          ) : null}
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  );
}
