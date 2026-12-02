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
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "../../components/ui/card";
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
      <div className="flex justify-end">
        <Link
          to="/settings/accounts/new"
          className="inline-flex h-7 items-center gap-1.5 rounded-md border border-input bg-background px-2.5 text-xs font-medium text-foreground transition-colors hover:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
        >
          <Plus className="size-3.5" />
          New Profile
        </Link>
      </div>

      {accountsQuery.isPending ? (
        <p className="text-xs text-muted-foreground">Loading profiles…</p>
      ) : null}
      {accountsQuery.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(accountsQuery.error)}</p>
      ) : null}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <CardTitle className="text-sm">Profiles</CardTitle>
          <CardDescription>
            One row per provider account. Sessions pin to a profile.
          </CardDescription>
        </CardHeader>
        <CardContent className="divide-y divide-border px-0 py-0">
          {!accountsQuery.isPending && !accountsQuery.isError && accounts.length === 0 ? (
            <EmptyState
              className="m-5"
              title="No account profiles"
              description="Create an account profile to isolate provider credentials and track quota."
            />
          ) : null}
          {accounts.map((account) => (
            <div
              key={account.profileId}
              className="flex items-center gap-3 px-4 py-2.5 transition-colors hover:bg-muted/40"
            >
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm font-medium text-foreground">{account.name}</p>
                <p className="truncate font-mono text-[10px] text-muted-foreground">
                  {SETTINGS_PROVIDER_LABEL[account.provider]} · {account.profileId}
                </p>
              </div>
              <Badge variant={account.authReady ? "success" : "warning"}>
                {account.authReady ? "Auth ready" : "Login required"}
              </Badge>
            </div>
          ))}
        </CardContent>
      </Card>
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
      <form onSubmit={(event) => void submit(event)}>
        <Card className="gap-0 py-0">
          <CardHeader className="border-b border-border px-5 py-4">
            <CardTitle className="text-sm">Profile details</CardTitle>
            <CardDescription>
              Credentials are read from the provider CLI or the extra environment.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4 px-5 py-4">
            <Field label="Profile name" htmlFor="profile-name" error={errors.name?.message}>
              <TextInput id="profile-name" placeholder="claude-work" {...register("name")} />
            </Field>
            <Field label="Provider" htmlFor="profile-provider">
              <NativeSelect
                id="profile-provider"
                {...register("provider", { valueAsNumber: true })}
              >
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
              <TextArea
                id="profile-env"
                placeholder="ANTHROPIC_BASE_URL=…"
                {...register("extraEnv")}
              />
            </Field>
            {createProfile.error ? (
              <p className="text-xs text-destructive">
                {describeConnectError(createProfile.error)}
              </p>
            ) : null}
          </CardContent>
          <div className="flex justify-end gap-2 border-t border-border px-5 py-3">
            <Button variant="ghost" onClick={onCancel}>
              Cancel
            </Button>
            <Button type="submit" disabled={isSubmitting}>
              {isSubmitting ? "Creating…" : "Create Profile"}
            </Button>
          </div>
        </Card>
      </form>
    </section>
  );
}
