// SPDX-License-Identifier: AGPL-3.0-or-later

import { useNavigate } from "@tanstack/react-router";
import { useCallback } from "react";

export function useNewSession(): () => void {
  const navigate = useNavigate();
  return useCallback(() => {
    void navigate({ to: "/" });
  }, [navigate]);
}
