import { useState } from "react";
import { AskKind, PermissionOptionKind, type AskOption, type AskRequest } from "@soramux/proto-ts";
import { usePendingAsks, useResolveAsk } from "../../api/asks";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { Card } from "../../components/ui/card";
import { EmptyState } from "../../components/ui/empty-state";
import { TextArea } from "../../components/ui/form";
import { cn } from "../../components/ui/cn";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function toolCallSummary(rawJson: string): string {
  if (rawJson.length === 0) {
    return "The agent requests permission to run a tool.";
  }
  try {
    const value: unknown = JSON.parse(rawJson);
    if (!isRecord(value)) {
      return "The agent requests permission to run a tool.";
    }
    const title = typeof value.title === "string" ? value.title : "";
    const kind = typeof value.kind === "string" ? value.kind : "";
    const status = typeof value.status === "string" ? value.status : "";
    const details = [kind, status].filter((part) => part.length > 0).join(" · ");
    return title.length > 0 ? (details.length > 0 ? `${title} (${details})` : title) : "Tool call";
  } catch {
    return "The agent requests permission to run a tool.";
  }
}

function optionVariant(option: AskOption): "primary" | "danger" | "secondary" {
  if (
    option.permissionKind === PermissionOptionKind.ALLOW_ONCE ||
    option.permissionKind === PermissionOptionKind.ALLOW_ALWAYS
  ) {
    return "primary";
  }
  if (
    option.permissionKind === PermissionOptionKind.REJECT_ONCE ||
    option.permissionKind === PermissionOptionKind.REJECT_ALWAYS
  ) {
    return "danger";
  }
  return "secondary";
}

function PermissionAsk({ ask }: { readonly ask: AskRequest }) {
  const resolveAsk = useResolveAsk();

  const resolve = async (selectedOptionId: string | undefined, cancelled = false) => {
    try {
      await resolveAsk.mutateAsync({
        askId: ask.askId,
        selectedOptionId: selectedOptionId ?? "",
        cancelled,
      });
    } catch {
      // The mutation error is rendered below.
    }
  };

  return (
    <div className="space-y-2">
      <p className="text-xs text-text-primary">{ask.question || "Permission requested"}</p>
      <p className="rounded-md bg-surface-base px-2 py-1.5 font-mono text-[10px] text-text-muted">
        {toolCallSummary(ask.acpToolCallJson)}
      </p>
      <div className="flex flex-wrap gap-1.5">
        {ask.options.map((option) => (
          <Button
            key={option.optionId}
            variant={optionVariant(option)}
            size="sm"
            disabled={resolveAsk.isPending}
            onClick={() => void resolve(option.optionId)}
          >
            {option.label || option.optionId}
          </Button>
        ))}
        <Button
          variant="ghost"
          size="sm"
          disabled={resolveAsk.isPending}
          onClick={() => void resolve(undefined, true)}
        >
          Cancel
        </Button>
      </div>
      {resolveAsk.error ? (
        <p className="text-[10px] text-status-failed">{describeConnectError(resolveAsk.error)}</p>
      ) : null}
    </div>
  );
}

function QuestionAsk({ ask }: { readonly ask: AskRequest }) {
  const resolveAsk = useResolveAsk();
  const [answer, setAnswer] = useState("");
  const isElicitation = ask.kind === AskKind.ELICITATION;

  const resolve = async (cancelled = false) => {
    try {
      await resolveAsk.mutateAsync({
        askId: ask.askId,
        answer,
        cancelled,
      });
    } catch {
      // The mutation error is rendered below.
    }
  };

  return (
    <div className="space-y-2">
      <p className="text-xs text-text-primary">{ask.question || "The agent has a question"}</p>
      {ask.suggestedOptions.length > 0 ? (
        <div className="flex flex-wrap gap-1.5">
          {ask.suggestedOptions.map((option) => (
            <button
              key={option}
              type="button"
              className={cn(
                "rounded-full border border-border px-2 py-1 text-[10px] text-text-secondary transition-colors hover:border-accent hover:text-text-primary",
                answer === option && "border-accent bg-accent/15 text-accent",
              )}
              onClick={() => setAnswer(option)}
            >
              {option}
            </button>
          ))}
        </div>
      ) : null}
      <TextArea
        aria-label={isElicitation ? "Structured answer JSON" : "Answer"}
        placeholder={isElicitation ? '{"field": "value"}' : "Type your answer…"}
        value={answer}
        onChange={(event) => setAnswer(event.target.value)}
      />
      {isElicitation ? (
        <p className="text-[10px] text-text-muted">
          Elicitation answers are sent as a JSON object matching the agent schema.
        </p>
      ) : null}
      <div className="flex flex-wrap gap-1.5">
        <Button
          variant="primary"
          size="sm"
          disabled={resolveAsk.isPending || answer.trim().length === 0}
          onClick={() => void resolve(false)}
        >
          Submit
        </Button>
        <Button
          variant="ghost"
          size="sm"
          disabled={resolveAsk.isPending}
          onClick={() => void resolve(true)}
        >
          Cancel
        </Button>
      </div>
      {resolveAsk.error ? (
        <p className="text-[10px] text-status-failed">{describeConnectError(resolveAsk.error)}</p>
      ) : null}
    </div>
  );
}

function AskCard({ ask }: { readonly ask: AskRequest }) {
  return (
    <li className="rounded-md border border-border bg-surface-base p-3">
      <div className="mb-2 flex items-start justify-between gap-2">
        <Badge
          tone={
            ask.kind === AskKind.PERMISSION
              ? "warning"
              : ask.kind === AskKind.ELICITATION
                ? "info"
                : "accent"
          }
        >
          {ask.kind === AskKind.PERMISSION
            ? "Permission"
            : ask.kind === AskKind.ELICITATION
              ? "Elicitation"
              : "Question"}
        </Badge>
        <span className="truncate font-mono text-[10px] text-text-muted">{ask.sessionId}</span>
      </div>
      {ask.kind === AskKind.PERMISSION ? <PermissionAsk ask={ask} /> : <QuestionAsk ask={ask} />}
    </li>
  );
}

export function NeedsAttentionPanel() {
  const asksQuery = usePendingAsks();
  const asks = asksQuery.data?.asks ?? [];

  return (
    <Card className="flex min-h-0 flex-col">
      <header className="flex items-center gap-2 border-b border-border px-3 py-2">
        <h2 className="text-xs font-semibold uppercase tracking-wide text-text-secondary">
          Needs Attention
        </h2>
        <Badge tone={asks.length > 0 ? "warning" : "neutral"}>{asks.length}</Badge>
      </header>
      <div className="min-h-0 flex-1 overflow-auto p-2">
        {asksQuery.isPending ? (
          <p className="px-2 py-3 text-xs text-text-muted">Checking the inbox…</p>
        ) : null}
        {asksQuery.isError ? (
          <p className="px-2 py-3 text-xs text-status-failed">
            {describeConnectError(asksQuery.error)}
          </p>
        ) : null}
        {!asksQuery.isPending && !asksQuery.isError && asks.length === 0 ? (
          <EmptyState
            title="Inbox clear"
            description="Agent questions and approvals appear here."
          />
        ) : null}
        <ul className="space-y-2">
          {asks.map((ask) => (
            <AskCard key={ask.askId} ask={ask} />
          ))}
        </ul>
      </div>
    </Card>
  );
}
