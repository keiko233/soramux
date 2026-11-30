import { useQuery } from "@connectrpc/connect-query";
import { SessionService } from "@soramux/proto-ts";

/**
 * Connect-Query usage lives exclusively in `src/api/`. UI code consumes these
 * hooks and never touches the transport or generated clients directly.
 */
export function useActiveSessions() {
  return useQuery(SessionService.method.listSessions, { includeStopped: false });
}
