// SPDX-License-Identifier: AGPL-3.0-or-later

import Eye from "~icons/solar/eye-linear";
import Shield from "~icons/solar/shield-linear";
import { useState } from "react";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { m } from "../../paraglide/messages.js";

export interface SecretAskInputProps {
  readonly busy: boolean;
  readonly onSubmitSecret: (secret: string) => Promise<void>;
  readonly onDismiss: () => Promise<void>;
}

/**
 * Masked zero-echo secret input for `AskKind.SECRET` (ADR 0017 §5.2).
 *
 * Clears the in-memory React state immediately after submission and disables
 * browser autofill/spellcheck so ephemeral credentials are never echoed into
 * the DOM transcript or browser form history.
 */
export function SecretAskInput({ busy, onSubmitSecret, onDismiss }: SecretAskInputProps) {
  const [secret, setSecret] = useState("");
  const [revealed, setRevealed] = useState(false);

  const handleSubmit = async () => {
    if (secret.length === 0 || busy) {
      return;
    }
    const payload = secret;
    setSecret("");
    setRevealed(false);
    await onSubmitSecret(payload);
  };

  return (
    <form
      className="flex flex-col gap-2.5 px-4 pt-1 pb-4"
      autoComplete="off"
      onSubmit={(event) => {
        event.preventDefault();
        void handleSubmit();
      }}
    >
      <div className="flex items-start gap-2 bg-s1 px-3 py-2 text-[11.5px] leading-4 text-tx2">
        <Shield className="mt-0.5 size-3.5 shrink-0 text-ok" aria-hidden="true" />
        <span>{m.spec02_secret_zero_echo_notice()}</span>
      </div>
      <div className="flex items-center gap-2">
        <Input
          type={revealed ? "text" : "password"}
          value={secret}
          disabled={busy}
          autoComplete="off"
          spellCheck={false}
          data-lpignore="true"
          data-1p-ignore="true"
          aria-label={m.spec02_secret_badge()}
          placeholder={m.spec02_secret_placeholder()}
          onChange={(event) => setSecret(event.target.value)}
          className="min-w-0 flex-1 font-mono text-[13px]"
        />
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          disabled={busy || secret.length === 0}
          aria-label={revealed ? m.spec02_secret_hide() : m.spec02_secret_reveal()}
          title={revealed ? m.spec02_secret_hide() : m.spec02_secret_reveal()}
          onClick={() => setRevealed((current) => !current)}
          className="text-tx3"
        >
          <Eye className="size-4" />
        </Button>
      </div>
      <div className="flex items-center justify-between gap-3">
        <span className="inline-flex items-center gap-1.5 text-[11px] font-medium text-ok">
          {m.spec02_secret_badge()}
        </span>
        <div className="flex items-center gap-2">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => {
              setSecret("");
              setRevealed(false);
              void onDismiss();
            }}
          >
            {m.spec02_secret_cancel()}
          </Button>
          <Button type="submit" variant="primary" size="sm" disabled={busy || secret.length === 0}>
            {m.spec02_secret_submit()}
          </Button>
        </div>
      </div>
    </form>
  );
}
