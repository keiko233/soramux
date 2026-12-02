// SPDX-License-Identifier: AGPL-3.0-or-later

import { zodResolver } from "@hookform/resolvers/zod";
import { Link } from "@tanstack/react-router";
import { Plus } from "lucide-react";
import { useForm } from "react-hook-form";
import { z } from "zod";
import { AgentProvider } from "@soramux/proto-ts";
import { useAccounts, useCreateAccountProfile } from "../../api/accounts";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import { Field, NativeSelect, TextArea, TextInput } from "../../components/ui/form";
import { invalidateAcrossWindows } from "../../platform/use-window-lifecycle";
import { SETTINGS_PROVIDER_LABEL } from "./labels";

const CREATE_PROVIDERS = [
  AgentProvider.CLAUDE_CODE,
  AgentProvider.CODEX,
  AgentProvider.ANTIGRAVITY,
  AgentProvider.OPENCODE,
  AgentProvider.CURSOR,
  AgentProvider.CUSTOM,
] as const;

const createProfileSchema = z.object({
  name: z.string().trim().min(1, "A profile name is required").max(80),
  provider: z.number().int().min(1, "Choose a provider"),
  extraEnv: z.string(),
});

type CreateProfileValues = z.infer<typeof createProfileSchema>;

function parseExtraEnv(raw: string): Record<string, string> {
  const env: Record<string, string> = {};
  for (const line of raw.split("\n")) {
    const trimmed = line.trim();
    if (trimmed.length === 0) {
      continue;
    }
    const separator = trimmed.indexOf("=");
    if (separator > 0) {
      env[trimmed.slice(0, separator).trim()] = trimmed.slice(separator + 1).trim();
    }
  }
  return env;
}

export function AccountsListSection() {
  const accountsQuery = useAccounts();
  const accounts = accountsQuery.data?.accounts ?? [];

  return (
    <section className="space-y-4">
      <header className="flex flex-wrap items-center justify-between gap-2 border-b border-border pb-3">
        <div>
          <h2 className="text-sm font-semibold text-text-primary">Account Profiles</h2>
          <p className="mt-0.5 text-xs text-text-muted">
            Profiles isolate provider config and credentials per account.
          </p>
        </div>
        <Link
          to="/settings/accounts/new"
          className="inline-flex h-7 items-center gap-1.5 rounded-md border border-border bg-surface-overlay px-2.5 text-xs font-medium text-text-primary transition-colors hover:border-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus-ring"
        >
          <Plus className="size-3.5" />
          New Profile
        </Link>
      </header>

      {accountsQuery.isPending ? (
        <p className="text-xs text-text-muted">Loading profiles…</p>
      ) : null}
      {accountsQuery.isError ? (
        <p className="text-xs text-status-failed">{describeConnectError(accountsQuery.error)}</p>
      ) : null}

      {!accountsQuery.isPending && !accountsQuery.isError && accounts.length === 0 ? (
        <EmptyState
          title="No account profiles"
          description="Create an account profile to isolate provider credentials and track quota."
        />
      ) : null}

      <ul className="space-y-2">
        {accounts.map((account) => (
          <li
            key={account.profileId}
            className="flex items-center justify-between gap-3 rounded-md border border-border bg-surface-raised p-3"
          >
            <div className="min-w-0">
              <p className="truncate text-xs font-medium text-text-primary">{account.name}</p>
              <p className="mt-0.5 truncate font-mono text-[10px] text-text-muted">
                {SETTINGS_PROVIDER_LABEL[account.provider]} · {account.profileId}
              </p>
            </div>
            <Badge tone={account.authReady ? "running" : "warning"}>
              {account.authReady ? "Auth ready" : "Login required"}
            </Badge>
          </li>
        ))}
      </ul>
    </section>
  );
}

export function CreateAccountProfileSection({
  onCreated,
  onCancel,
}: {
  readonly onCreated: () => void;
  readonly onCancel: () => void;
}) {
  const createProfile = useCreateAccountProfile();
  const {
    register,
    handleSubmit,
    formState: { errors, isSubmitting },
  } = useForm<CreateProfileValues>({
    resolver: zodResolver(createProfileSchema),
    defaultValues: { name: "", provider: AgentProvider.CLAUDE_CODE, extraEnv: "" },
  });

  const submit = handleSubmit(async (values) => {
    try {
      await createProfile.mutateAsync({
        name: values.name.trim(),
        provider: values.provider,
        extraEnv: parseExtraEnv(values.extraEnv),
      });
      invalidateAcrossWindows("accounts");
      onCreated();
    } catch {
      // The mutation error is rendered below.
    }
  });

  return (
    <section className="space-y-4">
      <header className="border-b border-border pb-3">
        <h2 className="text-sm font-semibold text-text-primary">Create Account Profile</h2>
        <p className="mt-0.5 text-xs text-text-muted">
          Dedicated profile route inside Settings (no nested modal dialog).
        </p>
      </header>

      <form className="max-w-lg space-y-3" onSubmit={(event) => void submit(event)}>
        <Field label="Profile name" htmlFor="profile-name" error={errors.name?.message}>
          <TextInput id="profile-name" placeholder="claude-work" {...register("name")} />
        </Field>
        <Field label="Provider" htmlFor="profile-provider">
          <NativeSelect id="profile-provider" {...register("provider", { valueAsNumber: true })}>
            {CREATE_PROVIDERS.map((provider) => (
              <option key={provider} value={provider}>
                {SETTINGS_PROVIDER_LABEL[provider]}
              </option>
            ))}
          </NativeSelect>
        </Field>
        <Field
          label="Extra environment"
          htmlFor="profile-env"
          hint="Optional KEY=VALUE pairs, one per line"
        >
          <TextArea id="profile-env" placeholder="ANTHROPIC_BASE_URL=…" {...register("extraEnv")} />
        </Field>
        {createProfile.error ? (
          <p className="text-xs text-status-failed">{describeConnectError(createProfile.error)}</p>
        ) : null}
        <div className="flex justify-end gap-2 pt-2">
          <Button variant="ghost" onClick={onCancel}>
            Cancel
          </Button>
          <Button variant="primary" type="submit" disabled={isSubmitting}>
            {isSubmitting ? "Creating…" : "Create Profile"}
          </Button>
        </div>
      </form>
    </section>
  );
}
