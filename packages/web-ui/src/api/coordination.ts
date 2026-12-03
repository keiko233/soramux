// SPDX-License-Identifier: AGPL-3.0-or-later

import { skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import type { QueryClient } from "@tanstack/react-query";
import {
  CoordinationService,
  TaskWorkState,
  type DelegatedTask,
  type ListSubagentsResponse,
} from "@soramux/proto-ts";
import { clusterTransportKey, getActiveClusterId } from "./cluster-selection";
import { queryClient } from "./query-client";
import { useClusterTransport } from "./transport";

const COORDINATION_SERVICE = "soramux.v1.CoordinationService";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isTerminalTaskState(state: TaskWorkState): boolean {
  return (
    state === TaskWorkState.RESULT_AVAILABLE ||
    state === TaskWorkState.FAILED ||
    state === TaskWorkState.CANCELLED
  );
}

function findSubagentQueries(client: QueryClient, clusterId: string) {
  const transportKey = clusterTransportKey(clusterId);
  return client.getQueryCache().findAll({
    predicate: (query) => {
      const meta = query.queryKey[1];
      return (
        isRecord(meta) &&
        meta.serviceName === COORDINATION_SERVICE &&
        meta.methodName === "ListSubagents" &&
        meta.transport === transportKey
      );
    },
  });
}

/**
 * Upserts (or removes, for a finished task hidden by `includeFinished = false`)
 * a delegated task in every matching `ListSubagents` cache.
 */
function patchDelegatedTaskCaches(
  client: QueryClient,
  task: DelegatedTask,
  clusterId = getActiveClusterId(),
): void {
  for (const query of findSubagentQueries(client, clusterId)) {
    const meta = query.queryKey[1];
    const input = isRecord(meta) && isRecord(meta.input) ? meta.input : undefined;
    if (input?.sessionId !== task.parentSessionId) {
      continue;
    }
    const includeFinished = input.includeFinished === true;
    if (!includeFinished && isTerminalTaskState(task.workState)) {
      client.setQueryData<ListSubagentsResponse>(query.queryKey, (previous) =>
        previous === undefined
          ? previous
          : {
              ...previous,
              tasks: previous.tasks.filter((item) => item.taskId !== task.taskId),
            },
      );
      continue;
    }
    client.setQueryData<ListSubagentsResponse>(query.queryKey, (previous) => {
      if (previous === undefined) {
        return previous;
      }
      const index = previous.tasks.findIndex((item) => item.taskId === task.taskId);
      const tasks =
        index === -1
          ? [...previous.tasks, task]
          : previous.tasks.map((item, itemIndex) => (itemIndex === index ? task : item));
      return { ...previous, tasks };
    });
  }
}

export function useSubagents(sessionId: string | undefined, includeFinished = true) {
  const transport = useClusterTransport();
  return useQuery(
    CoordinationService.method.listSubagents,
    sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId, includeFinished },
    { transport },
  );
}

export function useTaskStatus(
  sessionId: string | undefined,
  taskId: string | undefined,
  enabled = true,
) {
  const transport = useClusterTransport();
  return useQuery(
    CoordinationService.method.getTaskStatus,
    !enabled ||
      sessionId === undefined ||
      sessionId.length === 0 ||
      taskId === undefined ||
      taskId.length === 0
      ? skipToken
      : { sessionId, taskId },
    { transport },
  );
}

export function useCancelTask() {
  const transport = useClusterTransport();
  return useMutation(CoordinationService.method.cancelTask, {
    transport,
    onSuccess: (task) => {
      patchDelegatedTaskCaches(queryClient, task);
    },
  });
}
