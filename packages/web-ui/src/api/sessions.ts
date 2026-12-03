// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { SessionService } from "@soramux/proto-ts";
import { getActiveClusterId } from "./cluster-selection";
import { queryClient } from "./query-client";
import { getClusterTransport, useClusterTransport } from "./transport";

/**
 * Connect-Query usage lives exclusively in `src/api/`. UI code consumes these
 * hooks and never touches the transport or generated clients directly.
 */
export function sessionQueryOptions(sessionId: string, clusterId = getActiveClusterId()) {
  return createQueryOptions(
    SessionService.method.getSession,
    { sessionId },
    { transport: getClusterTransport(clusterId) },
  );
}

export function transcriptQueryOptions(sessionId: string, clusterId = getActiveClusterId()) {
  return createQueryOptions(
    SessionService.method.getTranscript,
    { sessionId, limit: 1000 },
    { transport: getClusterTransport(clusterId) },
  );
}

export function useSessions(includeStopped = true, clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(SessionService.method.listSessions, { includeStopped }, { transport });
}

export function useSession(sessionId: string | undefined) {
  const transport = useClusterTransport();
  return useQuery(
    SessionService.method.getSession,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId },
    { transport },
  );
}

export function useCreateSession() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.createSession, { transport });
}

export function useSendPrompt() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.sendPrompt, { transport });
}

export function useCancelPrompt() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.cancelPrompt, { transport });
}

/**
 * Live ACP model / reasoning-effort switch (ADR 0008). The RPC returns the
 * updated `Session`, which is written straight into the GetSession cache so the
 * composer chip reflects the change without waiting for the event stream.
 */
export function useSetSessionModel() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.setSessionModel, {
    transport,
    onSuccess: (session) => {
      queryClient.setQueryData(sessionQueryOptions(session.sessionId).queryKey, session);
    },
  });
}

export function useSetSessionMode() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.setSessionMode, { transport });
}

/** Live permission-policy switch (ADR 0011); patches the cached session. */
export function useSetSessionRuntimeMode() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.setSessionRuntimeMode, {
    transport,
    onSuccess: (session) => {
      queryClient.setQueryData(sessionQueryOptions(session.sessionId).queryKey, session);
    },
  });
}

export function useTranscript(sessionId: string | undefined) {
  const transport = useClusterTransport();
  return useQuery(
    SessionService.method.getTranscript,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId, limit: 1000 },
    { transport },
  );
}
