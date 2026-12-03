// SPDX-License-Identifier: AGPL-3.0-or-later

import type { Session } from "@soramux/proto-ts";
import { useState, type FormEvent } from "react";
import { Button } from "../../../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../../components/ui/dialog";
import { Input } from "../../../../components/ui/input";
import { m } from "../../../../paraglide/messages.js";

export type SessionManageTarget =
  | { readonly kind: "rename"; readonly session: Session }
  | { readonly kind: "delete"; readonly session: Session };

function RenameForm({
  session,
  busy,
  error,
  onClose,
  onSubmit,
}: {
  readonly session: Session;
  readonly busy: boolean;
  readonly error: string | null;
  readonly onClose: () => void;
  readonly onSubmit: (title: string) => void;
}) {
  const [draft, setDraft] = useState(session.title);
  const trimmed = draft.trim();

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (trimmed.length === 0 || trimmed === session.title) {
      return;
    }
    onSubmit(trimmed);
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-4">
      <DialogHeader>
        <DialogTitle>{m.session_manage_rename_title()}</DialogTitle>
        <DialogDescription>{m.session_manage_rename_description()}</DialogDescription>
      </DialogHeader>
      <Input
        autoFocus
        value={draft}
        maxLength={200}
        aria-label={m.session_manage_rename_title()}
        onChange={(event) => setDraft(event.target.value)}
      />
      {error !== null ? <p className="text-xs text-err">{error}</p> : null}
      <DialogFooter>
        <Button type="button" variant="ghost" onClick={onClose} disabled={busy}>
          {m.session_manage_cancel()}
        </Button>
        <Button
          type="submit"
          variant="primary"
          disabled={busy || trimmed.length === 0 || trimmed === session.title}
        >
          {m.session_manage_save()}
        </Button>
      </DialogFooter>
    </form>
  );
}

/**
 * Rename and hard-delete confirmations for a sidebar session. The parent owns the
 * mutations; this component only collects input and reports the intent.
 */
export function SessionManageDialog({
  target,
  busy,
  error,
  onClose,
  onRename,
  onDelete,
}: {
  readonly target: SessionManageTarget | null;
  readonly busy: boolean;
  readonly error: string | null;
  readonly onClose: () => void;
  readonly onRename: (sessionId: string, title: string) => void;
  readonly onDelete: (sessionId: string) => void;
}) {
  const sessionId = target?.session.sessionId ?? "";

  return (
    <Dialog
      open={target !== null}
      onOpenChange={(open) => {
        if (!open) {
          onClose();
        }
      }}
    >
      <DialogContent className="sm:max-w-sm">
        {target?.kind === "rename" ? (
          <RenameForm
            key={target.session.sessionId}
            session={target.session}
            busy={busy}
            error={error}
            onClose={onClose}
            onSubmit={(title) => onRename(sessionId, title)}
          />
        ) : null}
        {target?.kind === "delete" ? (
          <div className="flex flex-col gap-4">
            <DialogHeader>
              <DialogTitle>{m.session_manage_delete_title()}</DialogTitle>
              <DialogDescription>
                {m.session_manage_delete_description({
                  title: target.session.title || m.session_untitled(),
                })}
              </DialogDescription>
            </DialogHeader>
            {error !== null ? <p className="text-xs text-err">{error}</p> : null}
            <DialogFooter>
              <Button type="button" variant="ghost" onClick={onClose} disabled={busy}>
                {m.session_manage_cancel()}
              </Button>
              <Button
                type="button"
                variant="destructive"
                disabled={busy}
                onClick={() => onDelete(sessionId)}
              >
                {m.session_manage_delete_confirm()}
              </Button>
            </DialogFooter>
          </div>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
