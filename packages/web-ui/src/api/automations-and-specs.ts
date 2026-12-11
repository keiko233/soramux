// SPDX-License-Identifier: AGPL-3.0-or-later

import { skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { AutomationService, CoordinationService } from "@soramux/proto-ts";
import { clusterTransportKey, getActiveClusterId } from "./cluster-selection";
import { queryClient } from "./query-client";
import { useClusterTransport } from "./transport";

const AUTOMATION_SERVICE = "soramux.v1.AutomationService";
const COORDINATION_SERVICE = "soramux.v1.CoordinationService";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function invalidateServiceMethods(
  serviceName: string,
  methods: ReadonlySet<string>,
  clusterId = getActiveClusterId(),
): Promise<void> {
  const transportKey = clusterTransportKey(clusterId);
  return queryClient.invalidateQueries({
    predicate: (query) => {
      const meta = query.queryKey[1];
      return (
        isRecord(meta) &&
        meta.transport === transportKey &&
        meta.serviceName === serviceName &&
        typeof meta.methodName === "string" &&
        methods.has(meta.methodName)
      );
    },
  });
}

export function useAutomationBots(projectId = "") {
  const transport = useClusterTransport();
  return useQuery(
    AutomationService.method.listBots,
    { projectId: projectId.trim() },
    { transport },
  );
}

export function useUpsertBot() {
  const transport = useClusterTransport();
  return useMutation(AutomationService.method.upsertBot, {
    transport,
    onSuccess: () => {
      void invalidateServiceMethods(AUTOMATION_SERVICE, new Set(["ListBots"]));
    },
  });
}

export function useDeleteBot() {
  const transport = useClusterTransport();
  return useMutation(AutomationService.method.deleteBot, {
    transport,
    onSuccess: () => {
      void invalidateServiceMethods(
        AUTOMATION_SERVICE,
        new Set(["ListBots", "ListAutomationRuns", "GetBotMemoryFiles"]),
      );
    },
  });
}

export function useBotMemoryFiles(botId: string | undefined) {
  const transport = useClusterTransport();
  const normalized = botId?.trim() ?? "";
  return useQuery(
    AutomationService.method.getBotMemoryFiles,
    normalized.length === 0 ? skipToken : { botId: normalized },
    { transport },
  );
}

export function useUpdateBotMemoryFiles() {
  const transport = useClusterTransport();
  return useMutation(AutomationService.method.updateBotMemoryFiles, {
    transport,
    onSuccess: () => {
      void invalidateServiceMethods(AUTOMATION_SERVICE, new Set(["GetBotMemoryFiles"]));
    },
  });
}

export function useTriggerBotNow() {
  const transport = useClusterTransport();
  return useMutation(AutomationService.method.triggerBotNow, {
    transport,
    onSuccess: () => {
      void invalidateServiceMethods(
        AUTOMATION_SERVICE,
        new Set(["ListAutomationRuns", "ListBots"]),
      );
    },
  });
}

export function useAutomationRuns(botId = "", limit = 25) {
  const transport = useClusterTransport();
  return useQuery(
    AutomationService.method.listAutomationRuns,
    { botId: botId.trim(), limit },
    { transport },
  );
}

export function useProjectIssues(projectId: string, source = "", query = "", limit = 25) {
  const transport = useClusterTransport();
  const normalizedProject = projectId.trim();
  return useQuery(
    AutomationService.method.listProjectIssues,
    normalizedProject.length === 0
      ? skipToken
      : {
          projectId: normalizedProject,
          source: source.trim(),
          query: query.trim(),
          limit,
        },
    { transport },
  );
}

export function useStartSessionFromIssue() {
  const transport = useClusterTransport();
  return useMutation(AutomationService.method.startSessionFromIssue, { transport });
}

export function useSetSessionPrWatch() {
  const transport = useClusterTransport();
  return useMutation(AutomationService.method.setSessionPrWatch, { transport });
}

export function useTaskSpecs(projectId = "") {
  const transport = useClusterTransport();
  return useQuery(
    CoordinationService.method.listTaskSpecs,
    { projectId: projectId.trim() },
    { transport },
  );
}

export function useUpsertTaskSpec() {
  const transport = useClusterTransport();
  return useMutation(CoordinationService.method.upsertTaskSpec, {
    transport,
    onSuccess: () => {
      void invalidateServiceMethods(
        COORDINATION_SERVICE,
        new Set(["ListTaskSpecs", "GetTaskSpec"]),
      );
    },
  });
}

export function useExecuteTaskSpec() {
  const transport = useClusterTransport();
  return useMutation(CoordinationService.method.executeTaskSpec, {
    transport,
    onSuccess: () => {
      void invalidateServiceMethods(
        COORDINATION_SERVICE,
        new Set(["ListTaskSpecs", "GetTaskSpec"]),
      );
    },
  });
}

export function useRaceGroups(projectId = "") {
  const transport = useClusterTransport();
  return useQuery(
    CoordinationService.method.listRaceGroups,
    { projectId: projectId.trim() },
    { transport },
  );
}

export function useStartRace() {
  const transport = useClusterTransport();
  return useMutation(CoordinationService.method.startRace, {
    transport,
    onSuccess: () => {
      void invalidateServiceMethods(
        COORDINATION_SERVICE,
        new Set(["ListRaceGroups", "GetRaceGroup"]),
      );
    },
  });
}

export function useSelectRaceWinner() {
  const transport = useClusterTransport();
  return useMutation(CoordinationService.method.selectRaceWinner, {
    transport,
    onSuccess: () => {
      void invalidateServiceMethods(
        COORDINATION_SERVICE,
        new Set(["ListRaceGroups", "GetRaceGroup"]),
      );
    },
  });
}
