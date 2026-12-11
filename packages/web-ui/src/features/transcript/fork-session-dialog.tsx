// SPDX-License-Identifier: AGPL-3.0-or-later

import { GeneratedTextKind, type Session } from "@soramux/proto-ts";
import { useNavigate } from "@tanstack/react-router";
import Star from "~icons/solar/star-linear";
import { useState } from "react";
import { useAgentCapabilities } from "../../api/cluster";
import { describeConnectError } from "../../api/errors";
import { useForkSession, useGenerateSessionText } from "../../api/session-turns";
import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import { Label } from "../../components/ui/label";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { Switch } from "../../components/ui/switch";
import { Textarea } from "../../components/ui/textarea";
import { m } from "../../paraglide/messages.js";

const INHERIT_PROVIDER_VALUE = "__inherit__";

export interface ForkSessionDialogProps {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly session: Session;
  readonly providerName: string;
  readonly checkpointId: string;
  readonly isSideChat: boolean;
  readonly defaultPrompt?: string;
}

function ForkSessionDialogBody({
  onOpenChange,
  session,
  providerName,
  checkpointId,
  isSideChat,
  defaultPrompt,
}: Omit<ForkSessionDialogProps, "open">) {
  const navigate = useNavigate();
  const capabilities = useAgentCapabilities();
  const forkSession = useForkSession();
  const generateText = useGenerateSessionText();
  const [targetProviderId, setTargetProviderId] = useState(INHERIT_PROVIDER_VALUE);
  const [createWorktree, setCreateWorktree] = useState(!isSideChat && session.projectId.length > 0);
  const [initialPrompt, setInitialPrompt] = useState(defaultPrompt ?? "");

  const availableProviders = (capabilities.data?.agents ?? []).filter(
    (agent) => agent.providerId.length > 0 && agent.providerId !== "terminal",
  );

  const handleSuggestPrompt = async () => {
    try {
      const generated = await generateText.mutateAsync({
        sessionId: session.sessionId,
        kind: GeneratedTextKind.SESSION_TITLE,
      });
      if (generated.title.trim().length > 0 && initialPrompt.trim().length === 0) {
        setInitialPrompt(generated.title.trim());
      }
    } catch {
      // Optional suggestion helper; error rendered if fork fails.
    }
  };

  const handleSubmit = async () => {
    try {
      const created = await forkSession.mutateAsync({
        sourceSessionId: session.sessionId,
        checkpointId,
        targetProviderId: targetProviderId === INHERIT_PROVIDER_VALUE ? "" : targetProviderId,
        createWorktree: !isSideChat && createWorktree,
        isSideChat,
        initialPrompt: initialPrompt.trim(),
      });
      onOpenChange(false);
      await navigate({
        to: "/session/$sessionId",
        params: { sessionId: created.sessionId },
      });
    } catch {
      // Mutation error rendered below.
    }
  };

  return (
    <DialogContent className="sm:max-w-md">
      <DialogHeader>
        <DialogTitle>
          {isSideChat ? m.spec02_side_dialog_title() : m.spec02_fork_dialog_title()}
        </DialogTitle>
        <DialogDescription>
          {isSideChat ? m.spec02_side_dialog_description() : m.spec02_fork_dialog_description()}
        </DialogDescription>
      </DialogHeader>

      <div className="flex flex-col gap-4 py-2">
        <div className="flex flex-col gap-1.5">
          <Label htmlFor="fork-provider-select">{m.spec02_fork_provider_label()}</Label>
          <Select value={targetProviderId} onValueChange={setTargetProviderId}>
            <SelectTrigger id="fork-provider-select" className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={INHERIT_PROVIDER_VALUE}>
                {m.spec02_fork_inherit_provider({ provider: providerName })}
              </SelectItem>
              {availableProviders.map((agent) => (
                <SelectItem key={agent.providerId} value={agent.providerId}>
                  {agent.displayName || agent.providerId}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>

        {!isSideChat && session.projectId.length > 0 ? (
          <div className="flex items-center justify-between gap-3 bg-s2 px-3 py-2.5">
            <Label htmlFor="fork-worktree-switch" className="cursor-pointer text-[13px]">
              {m.spec02_fork_worktree_label()}
            </Label>
            <Switch
              id="fork-worktree-switch"
              checked={createWorktree}
              onCheckedChange={setCreateWorktree}
            />
          </div>
        ) : null}

        <div className="flex flex-col gap-1.5">
          <div className="flex items-center justify-between gap-2">
            <Label htmlFor="fork-initial-prompt">{m.spec02_fork_prompt_label()}</Label>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={generateText.isPending}
              onClick={() => void handleSuggestPrompt()}
              className="h-6 px-2 text-[11px] text-tx3"
            >
              <Star className="size-3" />
              {m.spec02_fork_suggest_title()}
            </Button>
          </div>
          <Textarea
            id="fork-initial-prompt"
            rows={3}
            value={initialPrompt}
            onChange={(event) => setInitialPrompt(event.target.value)}
            placeholder={m.spec02_fork_prompt_placeholder()}
            className="text-[13px]"
          />
        </div>

        {forkSession.error ? (
          <p className="text-[12px] text-err">{describeConnectError(forkSession.error)}</p>
        ) : null}
      </div>

      <DialogFooter>
        <Button
          type="button"
          variant="ghost"
          disabled={forkSession.isPending}
          onClick={() => onOpenChange(false)}
        >
          {m.spec02_queue_cancel_edit()}
        </Button>
        <Button
          type="button"
          variant="primary"
          disabled={forkSession.isPending}
          onClick={() => void handleSubmit()}
        >
          {isSideChat ? m.spec02_side_submit() : m.spec02_fork_submit()}
        </Button>
      </DialogFooter>
    </DialogContent>
  );
}

export function ForkSessionDialog({
  open,
  onOpenChange,
  session,
  providerName,
  checkpointId,
  isSideChat,
  defaultPrompt = "",
}: ForkSessionDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {open ? (
        <ForkSessionDialogBody
          key={`${session.sessionId}:${checkpointId}:${String(isSideChat)}:${defaultPrompt}`}
          onOpenChange={onOpenChange}
          session={session}
          providerName={providerName}
          checkpointId={checkpointId}
          isSideChat={isSideChat}
          defaultPrompt={defaultPrompt}
        />
      ) : null}
    </Dialog>
  );
}
