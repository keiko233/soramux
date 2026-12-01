import { skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { SessionService } from "@soramux/proto-ts";
import { useClusterTransport } from "./transport";

/**
 * Connect-Query usage lives exclusively in `src/api/`. UI code consumes these
 * hooks and never touches the transport or generated clients directly.
 */
export function useSessions(includeStopped = true) {
  const transport = useClusterTransport();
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

export function useStopSession() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.stopSession, { transport });
}

export function useSendPrompt() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.sendPrompt, { transport });
}

export function useCancelPrompt() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.cancelPrompt, { transport });
}

export function useSetSessionMode() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.setSessionMode, { transport });
}

export function useTranscript(sessionId: string | undefined) {
  const transport = useClusterTransport();
  return useQuery(
    SessionService.method.getTranscript,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId, limit: 1000 },
    { transport },
  );
}
