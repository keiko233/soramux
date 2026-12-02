// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { CreateAccountProfileSection } from "../../../../features/settings/accounts-settings-section";

export const Route = createFileRoute("/(settings)/settings/accounts/new")({
  component: NewAccountProfileRoute,
});

function NewAccountProfileRoute() {
  const navigate = Route.useNavigate();
  return (
    <CreateAccountProfileSection
      onCreated={() => void navigate({ to: "/settings/accounts" })}
      onCancel={() => void navigate({ to: "/settings/accounts" })}
    />
  );
}
