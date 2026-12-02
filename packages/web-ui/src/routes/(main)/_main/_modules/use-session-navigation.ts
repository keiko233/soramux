// SPDX-License-Identifier: AGPL-3.0-or-later

import { useNavigate } from "@tanstack/react-router";
import { useCallback } from "react";

export function useNewSession(): (projectId?: string) => void {
  const navigate = useNavigate();
  return useCallback(
    (projectId?: string) => {
      void navigate({
        to: "/",
        ...(projectId === undefined ? {} : { search: { project: projectId } }),
      });
    },
    [navigate],
  );
}
