// SPDX-License-Identifier: AGPL-3.0-or-later

import type { AgentProvider } from "@soramux/proto-ts";

/** One selectable `(provider, account profile, model, effort)` combination. */
export interface ModelChoice {
  readonly providerId: string;
  readonly profileId: string;
  readonly modelId: string;
  readonly effort: string;
}

interface ModelEffortEntry {
  readonly id: string;
  readonly name: string;
  readonly description: string;
}

/** One model row in the middle column. */
export interface ModelListEntry {
  readonly providerId: string;
  readonly provider: AgentProvider;
  readonly providerName: string;
  readonly profileId: string;
  readonly profileName: string;
  readonly badge: string | undefined;
  readonly modelId: string;
  readonly modelName: string;
  readonly modelShortName: string;
  readonly description: string;
  readonly efforts: readonly ModelEffortEntry[];
  readonly defaultEffort: string;
}

/** One `(providerId, profileId)` icon-rail instance. */
export interface ModelInstance {
  readonly providerId: string;
  readonly provider: AgentProvider;
  readonly providerName: string;
  readonly profileId: string;
  readonly profileName: string;
  readonly badge: string | undefined;
  readonly authRequired: boolean;
  readonly installHint: string;
  readonly models: readonly ModelListEntry[];
}

export interface FavoriteModel extends ModelChoice {
  readonly modelName: string;
  readonly providerName: string;
  readonly profileName: string;
  readonly badge: string | undefined;
  readonly provider: AgentProvider;
}
