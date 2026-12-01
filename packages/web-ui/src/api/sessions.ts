import { skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { SessionService } from "@soramux/proto-ts";

/**
 * Connect-Query usage lives exclusively in `src/api/`. UI code consumes these
 * hooks and never touches the transport or generated clients directly.
 */
export function useSessions(includeStopped = true) {
  return useQuery(SessionService.method.listSessions, { includeStopped });
}

export function useSession(sessionId: string | undefined) {
  return useQuery(
    SessionService.method.getSession,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId },
  );
}

export function useCreateSession() {
  return useMutation(SessionService.method.createSession);
}

export function useStopSession() {
  return useMutation(SessionService.method.stopSession);
}

export function useSendPrompt() {
  return useMutation(SessionService.method.sendPrompt);
}

export function useCancelPrompt() {
  return useMutation(SessionService.method.cancelPrompt);
}

export function useSetSessionMode() {
  return useMutation(SessionService.method.setSessionMode);
}

export function useTranscript(sessionId: string | undefined) {
  return useQuery(
    SessionService.method.getTranscript,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId, limit: 1000 },
  );
}
