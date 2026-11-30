import { createFileRoute } from "@tanstack/react-router";
import { AccountQuotaPanel } from "../features/accounts/AccountQuotaPanel";
import { NeedsAttentionPanel } from "../features/asks/NeedsAttentionPanel";
import { ActiveSessionsPanel } from "../features/sessions/ActiveSessionsPanel";

export const Route = createFileRoute("/")({
  component: HomePage,
});

function HomePage() {
  return (
    <main className="mx-auto grid max-w-5xl gap-4 p-6 md:grid-cols-3">
      <ActiveSessionsPanel />
      <NeedsAttentionPanel />
      <AccountQuotaPanel />
    </main>
  );
}
