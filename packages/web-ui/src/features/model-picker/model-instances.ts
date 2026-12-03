// SPDX-License-Identifier: AGPL-3.0-or-later

import type { AccountProfile, AgentCapability } from "@soramux/proto-ts";
import { deriveModelShortName, deriveShortBadge, shouldShowBadge } from "./model-picker-logic";
import type { ModelInstance, ModelListEntry } from "./model-picker-types";
import { hiddenModelKey } from "./model-visibility";

/** Display name for an account profile row. */
function profileDisplayName(profile: AccountProfile): string {
  return profile.name.length > 0 ? profile.name : profile.profileId;
}

/**
 * Normalizes a saved profile selection for one provider. An empty selection
 * means "the provider's default profile", which the daemon resolves to the
 * profile named `default`; map it to that profile's id when it is visible so
 * the Icon Rail and profile-scoped capability query agree.
 */
export function resolveAccountProfileId(
  profiles: readonly AccountProfile[],
  selectedProfileId: string,
): string {
  if (profiles.some((profile) => profile.profileId === selectedProfileId)) {
    return selectedProfileId;
  }
  return profiles.find((profile) => profile.name === "default")?.profileId ?? "";
}

function capabilityToEntry(
  capability: AgentCapability,
  providerId: string,
  providerName: string,
  profileId: string,
  profileName: string,
  badge: string | undefined,
): readonly ModelListEntry[] {
  return capability.models.map((model) => ({
    providerId,
    provider: capability.provider,
    providerName: capability.displayName.length > 0 ? capability.displayName : providerName,
    profileId,
    profileName,
    badge,
    modelId: model.id,
    modelName: model.name.length > 0 ? model.name : model.id,
    modelShortName: deriveModelShortName(model.name, model.shortName),
    description: model.description,
    efforts: model.supportedEfforts.map((effort) => ({
      id: effort.id,
      name: effort.name.length > 0 ? effort.name : effort.id,
      description: effort.description,
    })),
    defaultEffort: model.defaultEffort,
  }));
}

export interface BuildModelInstancesArgs {
  readonly agents: readonly AgentCapability[];
  /** Capability rows already scoped to the selected profile. */
  readonly profileCapability: AgentCapability | undefined;
  /** Additional profile-scoped capabilities keyed by `providerId\\u0000profileId`. */
  readonly profileCapabilities?: Readonly<Record<string, AgentCapability>>;
  readonly accounts: readonly AccountProfile[];
  readonly selectedProviderId: string;
  readonly selectedProfileId: string;
  /** `hiddenModelKey`s the user disabled in Settings; the selected model always stays. */
  readonly hiddenModels?: ReadonlySet<string>;
  readonly selectedModelId?: string;
}

/**
 * Builds the Home Icon Rail: one `(providerId, profileId)` instance per
 * available agent, expanded with its configured account profiles. When the
 * selected provider has no explicit profile, the implicit default (empty
 * profile id) instance is included so the active rail tile always resolves.
 */
export function buildModelInstances({
  agents,
  profileCapability,
  profileCapabilities,
  accounts,
  selectedProviderId,
  selectedProfileId,
  hiddenModels,
  selectedModelId,
}: BuildModelInstancesArgs): readonly ModelInstance[] {
  const profilesByProvider = new Map<string, AccountProfile[]>();
  for (const account of accounts) {
    const list = profilesByProvider.get(String(account.provider)) ?? [];
    list.push(account);
    profilesByProvider.set(String(account.provider), list);
  }

  const instances: ModelInstance[] = [];
  for (const agent of agents) {
    const providerId = agent.providerId;
    if (providerId.length === 0) {
      continue;
    }
    // Agents that cannot be launched (no ACP entrypoint, no CLI) are not offered; the selected
    // one stays so the active rail tile still resolves.
    if (!agent.acpAvailable && !agent.ptyAvailable && providerId !== selectedProviderId) {
      continue;
    }
    const profiles = profilesByProvider.get(String(agent.provider)) ?? [];
    const effectiveSelectedProfileId =
      providerId === selectedProviderId
        ? resolveAccountProfileId(profiles, selectedProfileId)
        : selectedProfileId;
    if (profiles.length === 0) {
      instances.push({
        providerId,
        provider: agent.provider,
        providerName: agent.displayName,
        profileId: "",
        profileName: "",
        badge: undefined,
        authRequired: agent.authRequired,
        installHint: agent.installHint,
        models: capabilityToEntry(agent, providerId, agent.displayName, "", "", undefined),
      });
      continue;
    }
    if (providerId === selectedProviderId && effectiveSelectedProfileId.length === 0) {
      const capability = profileCapability ?? agent;
      instances.push({
        providerId,
        provider: agent.provider,
        providerName: agent.displayName,
        profileId: "",
        profileName: "",
        badge: undefined,
        authRequired: capability.authRequired,
        installHint: capability.installHint.length > 0 ? capability.installHint : agent.installHint,
        models: capabilityToEntry(capability, providerId, agent.displayName, "", "", undefined),
      });
    }
    for (const profile of profiles) {
      const profileId = profile.profileId;
      const profileName = profileDisplayName(profile);
      const showBadge = shouldShowBadge(profile.shortBadge, profiles.length);
      const badge = showBadge ? deriveShortBadge(profile.shortBadge, profileName) : undefined;
      const scopedCapability = profileCapabilities?.[`${providerId}\u0000${profileId}`];
      const capability =
        providerId === selectedProviderId && profileId === effectiveSelectedProfileId
          ? (profileCapability ?? scopedCapability ?? agent)
          : (scopedCapability ?? agent);
      instances.push({
        providerId,
        provider: agent.provider,
        providerName: agent.displayName,
        profileId,
        profileName,
        badge,
        authRequired: capability.authRequired,
        installHint: capability.installHint.length > 0 ? capability.installHint : agent.installHint,
        models: capabilityToEntry(
          capability,
          providerId,
          agent.displayName,
          profileId,
          profileName,
          badge,
        ),
      });
    }
  }
  if (hiddenModels === undefined || hiddenModels.size === 0) {
    return instances;
  }
  return instances.map((instance) => ({
    ...instance,
    models: instance.models.filter(
      (model) =>
        !hiddenModels.has(hiddenModelKey(model.providerId, model.profileId, model.modelId)) ||
        (instance.providerId === selectedProviderId &&
          instance.profileId === selectedProfileId &&
          model.modelId === selectedModelId),
    ),
  }));
}
