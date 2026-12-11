// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import type { QueryClient } from "@tanstack/react-query";
import { useQueryClient } from "@tanstack/react-query";
import { useCallback } from "react";
import {
  SessionService,
  type DaemonEvent,
  type ListCheckpointsResponse,
  type PromptQueueState,
  type SessionCheckpoint,
} from "@soramux/proto-ts";
import { useWindowEvents } from "../platform/use-window-lifecycle";
import { getActiveClusterId } from "./cluster-selection";
import { sessionQueryOptions, transcriptQueryOptions } from "./sessions";
import { getClusterTransport, useClusterTransport } from "./transport";

interface SessionMethodMeta {
  readonly serviceName?: string;
  readonly methodName?: string;
}

function invalidateSessionLists(client: QueryClient): void {
  void client.invalidateQueries({
    predicate: (query) => {
      const meta: unknown = query.queryKey[1];
      return (
        typeof meta === "object" &&
        meta !== null &&
        (meta as SessionMethodMeta).serviceName === "soramux.v1.SessionService" &&
        (meta as SessionMethodMeta).methodName === "ListSessions"
      );
    },
  });
}

function checkpointsQueryOptions(sessionId: string, clusterId = getActiveClusterId()) {
  return createQueryOptions(
    SessionService.method.listCheckpoints,
    { sessionId },
    { transport: getClusterTransport(clusterId) },
  );
}

function promptQueueQueryOptions(sessionId: string, clusterId = getActiveClusterId()) {
  return createQueryOptions(
    SessionService.method.getPromptQueue,
    { sessionId },
    { transport: getClusterTransport(clusterId) },
  );
}

/**
 * Pure helper applying a `checkpointCreated` payload onto a cached
 * `ListCheckpointsResponse` without duplicating IDs.
 */
export function mergeCheckpointIntoList(
  existing: readonly SessionCheckpoint[],
  incoming: SessionCheckpoint,
): SessionCheckpoint[] {
  const idx = existing.findIndex((item) => item.checkpointId === incoming.checkpointId);
  const next =
    idx === -1
      ? [...existing, incoming]
      : existing.map((item, itemIndex) => (itemIndex === idx ? incoming : item));
  return next.sort((left, right) => {
    if (left.createdUnixMs !== right.createdUnixMs) {
      return left.createdUnixMs < right.createdUnixMs ? -1 : 1;
    }
    return left.turnNumber - right.turnNumber;
  });
}

export function useCheckpoints(sessionId: string | undefined) {
  const transport = useClusterTransport();
  const client = useQueryClient();
  const query = useQuery(
    SessionService.method.listCheckpoints,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId },
    { transport },
  );

  const onEvent = useCallback(
    (event: DaemonEvent) => {
      if (sessionId === undefined || sessionId.length === 0) {
        return;
      }
      if (
        event.payload.case === "checkpointCreated" &&
        event.payload.value.sessionId === sessionId
      ) {
        const incoming = event.payload.value;
        const key = checkpointsQueryOptions(sessionId).queryKey;
        client.setQueryData<ListCheckpointsResponse>(key, (prev) => {
          if (prev === undefined) {
            return prev;
          }
          return {
            ...prev,
            checkpoints: mergeCheckpointIntoList(prev.checkpoints, incoming),
          };
        });
      }
    },
    [client, sessionId],
  );

  const onResync = useCallback(() => {
    if (sessionId !== undefined && sessionId.length > 0) {
      void client.invalidateQueries({
        queryKey: checkpointsQueryOptions(sessionId).queryKey,
      });
    }
  }, [client, sessionId]);

  useWindowEvents(onEvent, onResync);
  return query;
}

export function useRewindSession() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(SessionService.method.rewindSession, {
    transport,
    onSuccess: (session) => {
      client.setQueryData(sessionQueryOptions(session.sessionId).queryKey, session);
      void client.invalidateQueries({
        queryKey: transcriptQueryOptions(session.sessionId).queryKey,
      });
      void client.invalidateQueries({
        queryKey: checkpointsQueryOptions(session.sessionId).queryKey,
      });
      invalidateSessionLists(client);
    },
  });
}

export function usePromptQueue(sessionId: string | undefined) {
  const transport = useClusterTransport();
  const client = useQueryClient();
  const query = useQuery(
    SessionService.method.getPromptQueue,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId },
    { transport },
  );

  const onEvent = useCallback(
    (event: DaemonEvent) => {
      if (sessionId === undefined || sessionId.length === 0) {
        return;
      }
      if (
        event.payload.case === "promptQueueUpdated" &&
        event.payload.value.sessionId === sessionId
      ) {
        client.setQueryData<PromptQueueState>(
          promptQueueQueryOptions(sessionId).queryKey,
          event.payload.value,
        );
      }
    },
    [client, sessionId],
  );

  const onResync = useCallback(() => {
    if (sessionId !== undefined && sessionId.length > 0) {
      void client.invalidateQueries({
        queryKey: promptQueueQueryOptions(sessionId).queryKey,
      });
    }
  }, [client, sessionId]);

  useWindowEvents(onEvent, onResync);
  return query;
}

export function useEnqueuePrompt() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(SessionService.method.enqueuePrompt, {
    transport,
    onSuccess: (queueState) => {
      if (queueState.sessionId.length > 0) {
        client.setQueryData(promptQueueQueryOptions(queueState.sessionId).queryKey, queueState);
      }
    },
  });
}

export function useUpdateQueuedPrompt() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(SessionService.method.updateQueuedPrompt, {
    transport,
    onSuccess: (queueState) => {
      if (queueState.sessionId.length > 0) {
        client.setQueryData(promptQueueQueryOptions(queueState.sessionId).queryKey, queueState);
      }
    },
  });
}

export function useDeleteQueuedPrompt() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(SessionService.method.deleteQueuedPrompt, {
    transport,
    onSuccess: (queueState) => {
      if (queueState.sessionId.length > 0) {
        client.setQueryData(promptQueueQueryOptions(queueState.sessionId).queryKey, queueState);
      }
    },
  });
}

export function useSetSessionGoal() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(SessionService.method.setSessionGoal, {
    transport,
    onSuccess: (session) => {
      client.setQueryData(sessionQueryOptions(session.sessionId).queryKey, session);
      invalidateSessionLists(client);
    },
  });
}

export function useForkSession() {
  const transport = useClusterTransport();
  const client = useQueryClient();
  return useMutation(SessionService.method.forkSession, {
    transport,
    onSuccess: (session) => {
      client.setQueryData(sessionQueryOptions(session.sessionId).queryKey, session);
      invalidateSessionLists(client);
    },
  });
}

export function useGenerateSessionText() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.generateSessionText, { transport });
}
