// SPDX-License-Identifier: AGPL-3.0-or-later

import { zodResolver } from "@hookform/resolvers/zod";
import { useMemo } from "react";
import { useForm, useWatch } from "react-hook-form";
import { z } from "zod";
import { AgentProvider, AgentTransport, RuntimeKind, type Session } from "@soramux/proto-ts";
import { useAccounts } from "../../api/accounts";
import { describeConnectError } from "../../api/errors";
import { useCreateSession } from "../../api/sessions";
import { useProjects } from "../../api/workspace";
import { Button } from "../../components/ui/button";
import { Dialog } from "../../components/ui/dialog";
import { CheckboxRow, Field, NativeSelect, TextArea, TextInput } from "../../components/ui/form";
import { PROVIDER_LABEL } from "./labels";

const createSessionSchema = z.object({
  title: z.string().trim().min(1, "A title is required").max(160),
  provider: z.number().int().min(1, "Choose a provider"),
  profileId: z.string(),
  runtimeKind: z.number().int().min(0),
  projectId: z.string(),
  transport: z.number().int().min(0).max(2),
  createWorktree: z.boolean(),
  branchName: z.string(),
  initialPrompt: z.string(),
});

type CreateSessionValues = z.infer<typeof createSessionSchema>;

const DEFAULT_VALUES: CreateSessionValues = {
  title: "",
  provider: AgentProvider.CLAUDE_CODE,
  profileId: "",
  runtimeKind: RuntimeKind.UNSPECIFIED,
  projectId: "",
  transport: AgentTransport.UNSPECIFIED,
  createWorktree: true,
  branchName: "",
  initialPrompt: "",
};

const PROVIDERS = [
  AgentProvider.CLAUDE_CODE,
  AgentProvider.CODEX,
  AgentProvider.ANTIGRAVITY,
  AgentProvider.OPENCODE,
  AgentProvider.CURSOR,
  AgentProvider.CUSTOM,
] as const;

const RUNTIMES = [
  RuntimeKind.UNSPECIFIED,
  RuntimeKind.HOST,
  RuntimeKind.PODMAN,
  RuntimeKind.DOCKER,
] as const;

const RUNTIME_LABEL: Record<RuntimeKind, string> = {
  [RuntimeKind.UNSPECIFIED]: "Daemon default",
  [RuntimeKind.HOST]: "Host",
  [RuntimeKind.PODMAN]: "Podman",
  [RuntimeKind.DOCKER]: "Docker",
  [RuntimeKind.APPLE_CONTAINER]: "Apple Container",
  [RuntimeKind.WSL]: "WSL",
  [RuntimeKind.WIN_SANDBOX]: "Windows Sandbox",
  [RuntimeKind.KUBERNETES]: "Kubernetes",
};

interface CreateSessionDialogProps {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly onCreated?: (session: Session) => void;
}

export function CreateSessionDialog({ open, onOpenChange, onCreated }: CreateSessionDialogProps) {
  const createSession = useCreateSession();
  const accounts = useAccounts();
  const projects = useProjects();
  const {
    control,
    register,
    handleSubmit,
    formState: { errors, isSubmitting },
  } = useForm<CreateSessionValues>({
    resolver: zodResolver(createSessionSchema),
    defaultValues: DEFAULT_VALUES,
  });

  const provider = useWatch({ control, name: "provider" });
  const createWorktree = useWatch({ control, name: "createWorktree" });
  const profiles = useMemo(
    () => (accounts.data?.accounts ?? []).filter((profile) => profile.provider === provider),
    [accounts.data?.accounts, provider],
  );

  const submit = handleSubmit(async (values) => {
    try {
      const session = await createSession.mutateAsync({
        title: values.title.trim(),
        provider: values.provider,
        profileId: values.profileId,
        runtimeKind: values.runtimeKind,
        projectId: values.projectId,
        transport: values.transport,
        createWorktree: values.createWorktree,
        branchName: values.branchName.trim(),
        initialPrompt: values.initialPrompt,
      });
      onCreated?.(session);
      onOpenChange(false);
    } catch {
      // The mutation error is rendered below.
    }
  });

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="Create Session"
      description="Start an ACP-native agent session, with PTY fallback when the provider requires it."
    >
      <form className="space-y-3" onSubmit={(event) => void submit(event)}>
        <Field label="Title" htmlFor="session-title" error={errors.title?.message}>
          <TextInput id="session-title" placeholder="Fix the failing test" {...register("title")} />
        </Field>

        <div className="grid gap-3 sm:grid-cols-2">
          <Field label="Provider" htmlFor="session-provider">
            <NativeSelect id="session-provider" {...register("provider", { valueAsNumber: true })}>
              {PROVIDERS.map((value) => (
                <option key={value} value={value}>
                  {PROVIDER_LABEL[value]}
                </option>
              ))}
            </NativeSelect>
          </Field>
          <Field label="Account profile" htmlFor="session-profile" hint="Optional">
            <NativeSelect id="session-profile" {...register("profileId")}>
              <option value="">Default profile</option>
              {profiles.map((profile) => (
                <option key={profile.profileId} value={profile.profileId}>
                  {profile.name}
                  {profile.authReady ? "" : " (login required)"}
                </option>
              ))}
            </NativeSelect>
          </Field>
        </div>

        <div className="grid gap-3 sm:grid-cols-2">
          <Field label="Project" htmlFor="session-project" hint="Optional for the daemon default">
            <NativeSelect id="session-project" {...register("projectId")}>
              <option value="">Default project</option>
              {(projects.data?.projects ?? []).map((project) => (
                <option key={project.projectId} value={project.projectId}>
                  {project.name}
                </option>
              ))}
            </NativeSelect>
          </Field>
          <Field label="Runtime" htmlFor="session-runtime">
            <NativeSelect
              id="session-runtime"
              {...register("runtimeKind", { valueAsNumber: true })}
            >
              {RUNTIMES.map((value) => (
                <option key={value} value={value}>
                  {RUNTIME_LABEL[value]}
                </option>
              ))}
            </NativeSelect>
          </Field>
        </div>

        <div className="grid gap-3 sm:grid-cols-2">
          <Field label="Transport" htmlFor="session-transport" hint="Auto prefers ACP">
            <NativeSelect
              id="session-transport"
              {...register("transport", { valueAsNumber: true })}
            >
              <option value={AgentTransport.UNSPECIFIED}>Auto (ACP when available)</option>
              <option value={AgentTransport.ACP}>ACP</option>
              <option value={AgentTransport.PTY}>PTY fallback</option>
            </NativeSelect>
          </Field>
          <Field label="Branch" htmlFor="session-branch" hint="Optional">
            <TextInput
              id="session-branch"
              placeholder="feat/my-task"
              disabled={!createWorktree}
              {...register("branchName")}
            />
          </Field>
        </div>

        <CheckboxRow
          id="session-worktree"
          label="Create an isolated git worktree"
          {...register("createWorktree")}
        />

        <Field label="Initial prompt" htmlFor="session-prompt" hint="Optional">
          <TextArea
            id="session-prompt"
            placeholder="Describe what the agent should do…"
            {...register("initialPrompt")}
          />
        </Field>

        {createSession.error ? (
          <p className="text-xs text-status-failed">{describeConnectError(createSession.error)}</p>
        ) : null}

        <div className="flex justify-end gap-2 pt-1">
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button variant="primary" type="submit" disabled={isSubmitting}>
            {isSubmitting ? "Creating…" : "Create Session"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}
