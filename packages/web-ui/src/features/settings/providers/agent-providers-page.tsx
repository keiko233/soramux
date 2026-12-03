// SPDX-License-Identifier: AGPL-3.0-or-later

import type { AccountProfile } from "@soramux/proto-ts";
import { useEffect, useMemo, useState } from "react";
import Loader2 from "~icons/solar/refresh-circle-linear";
import Plus from "~icons/solar/add-linear";
import RotateCcw from "~icons/solar/rotate-anticlockwise-linear";
import ScanLine from "~icons/solar/scanner-linear";
import {
  useAccounts,
  useCheckAllAccountStatuses,
  useImportLocalProviders,
  useUpdateAccountProfile,
} from "../../../api/accounts";
import { describeConnectError } from "../../../api/errors";
import { AgentLogo } from "../../../components/agent-logo";
import { Button } from "../../../components/ui/button";
import { cn } from "../../../components/ui/cn";
import { Switch } from "../../../components/ui/switch";
import { m } from "../../../paraglide/messages.js";
import { getActiveLocale } from "../../../platform/locale";
import { invalidateAcrossWindows } from "../../../platform/use-window-lifecycle";
import { SettingsSectionLabel } from "../settings-panel";
import { AddProviderDialog, type AddProviderTab } from "./add-provider-dialog";
import { ProviderDetailPanel } from "./provider-detail-panel";
import {
  formatRelativeCheck,
  latestStatusCheckedUnixMs,
  profileProviderId,
  profileVersion,
  providerStatusSubtitle,
  providerStatusView,
  sortProviderProfiles,
} from "./provider-display";

function statusTone(profile: AccountProfile): "ok" | "warn" | "err" | "idle" {
  switch (providerStatusView(profile).kind) {
    case "authenticated":
      return "ok";
    case "unauthenticated":
      return "warn";
    case "error":
      return "err";
    case "disabled":
      return "idle";
  }
}

function isCustomProfile(profile: AccountProfile): boolean {
  const providerId = profileProviderId(profile);
  return providerId.startsWith("custom:") || providerId.startsWith("registry:");
}

function ProviderDot({ profile }: { readonly profile: AccountProfile }) {
  const tone = statusTone(profile);
  return (
    <span
      className={cn(
        "size-1.5 shrink-0",
        tone === "ok" && "bg-ok",
        tone === "warn" && "bg-warn",
        tone === "err" && "bg-err",
        tone === "idle" && "bg-idle",
      )}
      aria-hidden="true"
    />
  );
}

function ProviderListItem({
  profile,
  selected,
  onSelect,
}: {
  readonly profile: AccountProfile;
  readonly selected: boolean;
  readonly onSelect: () => void;
}) {
  const updateProfile = useUpdateAccountProfile();
  const version = profileVersion(profile);
  const tone = statusTone(profile);

  return (
    <div
      className={cn(
        "group relative flex min-h-[52px] w-full items-center gap-2.5 px-2.5 text-left transition-colors",
        selected ? "bg-s3" : "hover:bg-s2",
        !profile.enabled && "opacity-75",
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        aria-current={selected ? "true" : undefined}
        className="flex min-w-0 flex-1 items-center gap-2.5 py-2 text-left"
      >
        <span className="flex size-7 shrink-0 items-center justify-center bg-s3">
          <AgentLogo
            providerId={profileProviderId(profile)}
            provider={profile.provider}
            className="size-[18px]"
          />
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-1.5">
            <span className="truncate text-[13px] leading-5 font-medium text-foreground">
              {profile.name}
            </span>
            {version !== undefined ? (
              <span className="shrink-0 font-mono text-[10px] text-tx3">{version}</span>
            ) : null}
            {profile.status?.updateAvailable === true ? (
              <span className="inline-flex h-4 shrink-0 items-center bg-ac px-1 text-[10px] leading-none font-medium text-ac-ink">
                {m.settings_providers_update_tag()}
              </span>
            ) : null}
          </span>
          <span
            role="status"
            aria-label={m.settings_providers_status_aria({
              status: providerStatusSubtitle(profile),
            })}
            className={cn(
              "block truncate text-[12px] leading-4",
              tone === "warn" && "text-warn",
              tone === "err" && "text-err",
              (tone === "ok" || tone === "idle") && "text-tx3",
            )}
          >
            {providerStatusSubtitle(profile)}
          </span>
        </span>
      </button>
      <span
        data-testid="provider-enable-toggle"
        className="flex items-center gap-2"
        onClick={(event) => event.stopPropagation()}
        onKeyDown={(event) => event.stopPropagation()}
      >
        <Switch
          size="sm"
          checked={profile.enabled}
          aria-label={m.settings_providers_enable_aria({ name: profile.name })}
          disabled={updateProfile.isPending}
          onCheckedChange={(checked) => {
            updateProfile.mutate(
              { profileId: profile.profileId, enabled: checked },
              { onSuccess: () => invalidateAcrossWindows("accounts") },
            );
          }}
        />
        <ProviderDot profile={profile} />
      </span>
    </div>
  );
}

export interface AgentProvidersPageProps {
  readonly addDialogOpen?: boolean;
  readonly initialTab?: AddProviderTab;
  readonly onAddDialogOpenChange?: (open: boolean) => void;
}

export function AgentProvidersPage({
  addDialogOpen,
  initialTab = "builtin",
  onAddDialogOpenChange,
}: AgentProvidersPageProps) {
  const accountsQuery = useAccounts();
  const importLocal = useImportLocalProviders();
  const checkAll = useCheckAllAccountStatuses();
  const [selectedProfileId, setSelectedProfileId] = useState<string | undefined>(undefined);
  const [dialogOpen, setDialogOpen] = useState(addDialogOpen ?? false);
  const [dialogTab, setDialogTab] = useState<AddProviderTab>(initialTab);
  const [now, setNow] = useState(() => Date.now());
  const [notice, setNotice] = useState<string | undefined>(undefined);

  const profiles = useMemo(
    () => sortProviderProfiles(accountsQuery.data?.accounts ?? []),
    [accountsQuery.data?.accounts],
  );

  const effectiveSelectedProfileId =
    selectedProfileId !== undefined &&
    profiles.some((profile) => profile.profileId === selectedProfileId)
      ? selectedProfileId
      : profiles[0]?.profileId;

  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);

  const selectedProfile = useMemo(
    () => profiles.find((profile) => profile.profileId === effectiveSelectedProfileId),
    [profiles, effectiveSelectedProfileId],
  );

  const builtinProfiles = useMemo(
    () => profiles.filter((profile) => !isCustomProfile(profile)),
    [profiles],
  );
  const customProfiles = useMemo(
    () => profiles.filter((profile) => isCustomProfile(profile)),
    [profiles],
  );

  const openDialog = (tab: AddProviderTab) => {
    setDialogTab(tab);
    setDialogOpen(true);
    onAddDialogOpenChange?.(true);
  };

  const latestChecked = latestStatusCheckedUnixMs(profiles);
  const relativeChecked = formatRelativeCheck(latestChecked, now, getActiveLocale());

  return (
    <section className="flex min-h-0 flex-1 flex-col">
      <header className="flex flex-wrap items-start gap-3 px-4 pt-[22px] pb-3.5 sm:px-7">
        <div className="flex min-w-[240px] flex-1 flex-col gap-0.5">
          <h1 className="text-[20px] leading-7 font-semibold tracking-tight text-foreground">
            {m.settings_providers_title()}
          </h1>
          <p className="text-[13px] leading-5 text-tx3">{m.settings_providers_description()}</p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            type="button"
            size="sm"
            disabled={checkAll.isPending || profiles.length === 0}
            onClick={() => {
              setNotice(undefined);
              checkAll.mutate(
                { force: true },
                {
                  onSuccess: () => {
                    setNow(Date.now());
                    invalidateAcrossWindows("accounts");
                  },
                  onError: (error) => setNotice(describeConnectError(error)),
                },
              );
            }}
          >
            {checkAll.isPending ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <RotateCcw className="size-3.5" />
            )}
            {checkAll.isPending
              ? m.settings_providers_checking()
              : m.settings_providers_check_all()}
          </Button>
          <Button
            type="button"
            size="sm"
            disabled={importLocal.isPending}
            onClick={() => {
              setNotice(undefined);
              importLocal.mutate(
                { dryRun: false },
                {
                  onSuccess: (response) => {
                    invalidateAcrossWindows("accounts");
                    const imported = response.imported.length;
                    const skipped = response.skippedProviderIds.length;
                    setNotice(
                      imported > 0
                        ? imported === 1
                          ? m.settings_providers_imported_one({ count: imported })
                          : m.settings_providers_imported_other({ count: imported })
                        : skipped > 0
                          ? skipped === 1
                            ? m.settings_providers_skipped_one({ count: skipped })
                            : m.settings_providers_skipped_other({ count: skipped })
                          : m.settings_providers_import_done(),
                    );
                  },
                },
              );
            }}
          >
            {importLocal.isPending ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <ScanLine className="size-3.5" />
            )}
            {importLocal.isPending
              ? m.settings_providers_importing()
              : m.settings_providers_import_local()}
          </Button>
          <Button type="button" size="sm" variant="primary" onClick={() => openDialog("builtin")}>
            <Plus className="size-3.5" />
            {m.settings_providers_add()}
          </Button>
        </div>
      </header>

      {importLocal.isError ? (
        <p role="alert" className="px-4 text-xs text-err sm:px-7">
          {describeConnectError(importLocal.error)}
        </p>
      ) : null}
      {notice !== undefined ? (
        <p className="px-4 pb-2 text-[11px] text-tx3 sm:px-7">{notice}</p>
      ) : null}

      <div className="flex min-h-0 flex-1 flex-col border-t border-background lg:flex-row">
        <aside className="flex min-h-0 w-full shrink-0 flex-col bg-side py-3 lg:w-[300px] lg:border-r lg:border-background">
          <div className="min-h-0 flex-1 overflow-y-auto px-2">
            {accountsQuery.isPending ? (
              <p className="px-2.5 py-3 text-xs text-tx3">{m.settings_providers_list_loading()}</p>
            ) : null}
            {accountsQuery.isError ? (
              <p className="px-2.5 py-3 text-xs text-err">
                {describeConnectError(accountsQuery.error)}
              </p>
            ) : null}
            {!accountsQuery.isPending && !accountsQuery.isError && profiles.length === 0 ? (
              <div className="px-2.5 py-6 text-center">
                <p className="text-sm font-medium text-foreground">
                  {m.settings_providers_list_empty_title()}
                </p>
                <p className="mt-1 text-xs leading-relaxed text-tx3">
                  {m.settings_providers_list_empty_description()}
                </p>
              </div>
            ) : null}

            {builtinProfiles.length > 0 ? (
              <>
                <SettingsSectionLabel className="px-2.5 pt-1 pb-1.5">
                  {m.settings_providers_group_builtin()}
                </SettingsSectionLabel>
                <div className="flex flex-col gap-px">
                  {builtinProfiles.map((profile) => (
                    <ProviderListItem
                      key={profile.profileId}
                      profile={profile}
                      selected={profile.profileId === selectedProfile?.profileId}
                      onSelect={() => setSelectedProfileId(profile.profileId)}
                    />
                  ))}
                </div>
              </>
            ) : null}

            {customProfiles.length > 0 ? (
              <>
                <SettingsSectionLabel className="px-2.5 pt-3.5 pb-1.5">
                  {m.settings_providers_group_custom()}
                </SettingsSectionLabel>
                <div className="flex flex-col gap-px">
                  {customProfiles.map((profile) => (
                    <ProviderListItem
                      key={profile.profileId}
                      profile={profile}
                      selected={profile.profileId === selectedProfile?.profileId}
                      onSelect={() => setSelectedProfileId(profile.profileId)}
                    />
                  ))}
                </div>
              </>
            ) : null}
          </div>
          <div className="px-3 pt-2.5 pb-1 text-[11px] leading-4 text-tx3">
            {relativeChecked === undefined
              ? m.settings_providers_never_checked()
              : m.settings_providers_checked_at({ time: relativeChecked })}
          </div>
        </aside>

        {selectedProfile !== undefined ? (
          <ProviderDetailPanel
            key={selectedProfile.profileId}
            profile={selectedProfile}
            onDeleted={(profileId) => {
              if (profileId === effectiveSelectedProfileId) {
                setSelectedProfileId(undefined);
              }
            }}
          />
        ) : (
          <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-3 px-6 py-10 text-center">
            <span className="flex size-10 items-center justify-center bg-s3">
              <AgentLogo providerId="terminal" className="size-4" />
            </span>
            <div>
              <p className="text-sm leading-5 font-semibold text-foreground">
                {m.settings_providers_detail_empty_title()}
              </p>
              <p className="mt-1 max-w-sm text-[13px] leading-5 text-tx3">
                {m.settings_providers_detail_empty_description()}
              </p>
            </div>
            <div className="flex flex-wrap items-center justify-center gap-2">
              <Button
                type="button"
                size="sm"
                disabled={importLocal.isPending}
                onClick={() => importLocal.mutate({ dryRun: false })}
              >
                {importLocal.isPending ? (
                  <Loader2 className="size-3.5 animate-spin" />
                ) : (
                  <ScanLine className="size-3.5" />
                )}
                {m.settings_providers_import_local()}
              </Button>
              <Button
                type="button"
                size="sm"
                variant="primary"
                onClick={() => openDialog("builtin")}
              >
                <Plus className="size-3.5" />
                {m.settings_providers_add()}
              </Button>
            </div>
          </div>
        )}
      </div>

      <AddProviderDialog
        open={dialogOpen}
        initialTab={dialogTab}
        onOpenChange={(open) => {
          setDialogOpen(open);
          onAddDialogOpenChange?.(open);
        }}
        onCreated={(profileId) => {
          setDialogOpen(false);
          onAddDialogOpenChange?.(false);
          setSelectedProfileId(profileId);
        }}
      />
    </section>
  );
}
