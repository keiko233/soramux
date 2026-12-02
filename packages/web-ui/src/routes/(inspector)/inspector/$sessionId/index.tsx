// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute, redirect } from "@tanstack/react-router";

export const Route = createFileRoute("/(inspector)/inspector/$sessionId/")({
  beforeLoad: ({ params }) => {
    throw redirect({
      to: "/inspector/$sessionId/changes",
      params: { sessionId: params.sessionId },
      replace: true,
    });
  },
});
