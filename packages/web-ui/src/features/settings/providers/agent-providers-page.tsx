// SPDX-License-Identifier: AGPL-3.0-or-later

import type { AccountProfile } from "@soramux/proto-ts";
import { useEffect, useMemo, useState } from "react";
import ArrowUp from "~icons/solar/arrow-up-linear";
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
import { Badge } from "../../../components/ui/badge";
import { Button } from "../../../components/ui/button";
import { cn } from "../../../components/ui/cn";
import { Switch } from "../../../components/ui/switch";
import { m } from "../../../paraglide/messages.js";
import { getActiveLocale } from "../../../platform/locale";
import { invalidateAcrossWindows } from "../../../platform/use-window-lifecycle";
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
  const status = providerStatusView(profile);

  return (
    <div
      className={cn(
        "group relative flex w-full items-center gap-2 rounded-md border border-transparent px-2 py-2 text-left transition-colors",
        selected ? "border-border bg-muted/70" : "hover:bg-muted/40",
        !profile.enabled && "opacity-60",
      )}
    >
      <button
        type="button"
        onClick={onSelect}
        aria-current={selected ? "true" : undefined}
        className="flex min-w-0 flex-1 items-center gap-2 text-left focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
      >
        <span className="flex size-7 shrink-0 items-center justify-center rounded-md border border-border bg-background text-muted-foreground">
          <AgentLogo
            providerId={profileProviderId(profile)}
            provider={profile.provider}
            className="size-4"
          />
        </span>
        <span className="min-w-0 flex-1">
          <span className="flex items-center gap-1.5">
            <span className="truncate text-xs font-medium text-foreground">{profile.name}</span>
            {version !== undefined ? (
              <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
                {version}
              </span>
            ) : null}
            {profile.status?.updateAvailable === true ? (
              <ArrowUp
                className="size-3 shrink-0 text-warning"
                aria-label={m.settings_providers_update_available()}
              />
            ) : null}
          </span>
          <span
            role="status"
            aria-label={m.settings_providers_status_aria({
              status: providerStatusSubtitle(profile),
            })}
            className={cn(
              "block truncate text-[10px]",
              status.kind === "error" ? "text-destructive" : "text-muted-foreground",
            )}
          >
            {providerStatusSubtitle(profile)}
          </span>
        </span>
      </button>
      <span
        data-testid="provider-enable-toggle"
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

  const openDialog = (tab: AddProviderTab) => {
    setDialogTab(tab);
    setDialogOpen(true);
    onAddDialogOpenChange?.(true);
  };

  const latestChecked = latestStatusCheckedUnixMs(profiles);
  const relativeChecked = formatRelativeCheck(latestChecked, now, getActiveLocale());

  return (
    <section className="flex min-h-0 flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <h2 className="truncate text-sm font-medium tracking-tight text-foreground">
            {m.settings_providers_title()}
          </h2>
          <Button
            type="button"
            size="icon-sm"
            variant="ghost"
            aria-label={m.settings_providers_add_aria()}
            title={m.settings_providers_add()}
            onClick={() => openDialog("builtin")}
          >
            <Plus className="size-4" />
          </Button>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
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
              <Loader2 className="size-4 animate-spin" />
            ) : (
              <ScanLine className="size-4" />
            )}
            {importLocal.isPending
              ? m.settings_providers_importing()
              : m.settings_providers_import_local()}
          </Button>
          <Button
            type="button"
            size="sm"
            variant="outline"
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
              <Loader2 className="size-4 animate-spin" />
            ) : (
              <RotateCcw className="size-4" />
            )}
            {checkAll.isPending
              ? m.settings_providers_checking()
              : m.settings_providers_check_all()}
          </Button>
          <span className="inline-flex items-center gap-1 text-[11px] text-muted-foreground">
            <RotateCcw className="size-3.5" aria-hidden="true" />
            {relativeChecked === undefined
              ? m.settings_providers_never_checked()
              : m.settings_providers_checked_at({ time: relativeChecked })}
          </span>
        </div>
      </div>

      {importLocal.isError ? (
        <p role="alert" className="text-xs text-destructive">
          {describeConnectError(importLocal.error)}
        </p>
      ) : null}
      {notice !== undefined ? <p className="text-[11px] text-muted-foreground">{notice}</p> : null}

      <div className="flex min-h-[28rem] flex-col overflow-hidden rounded-xl border border-border bg-card lg:flex-row">
        <aside className="flex min-h-0 shrink-0 flex-col border-b border-border lg:w-[272px] lg:border-r lg:border-b-0">
          <div className="min-h-0 flex-1 overflow-y-auto p-1.5">
            {accountsQuery.isPending ? (
              <p className="px-2 py-3 text-xs text-muted-foreground">
                {m.settings_providers_list_loading()}
              </p>
            ) : null}
            {accountsQuery.isError ? (
              <p className="px-2 py-3 text-xs text-destructive">
                {describeConnectError(accountsQuery.error)}
              </p>
            ) : null}
            {!accountsQuery.isPending && !accountsQuery.isError && profiles.length === 0 ? (
              <div className="px-3 py-6 text-center">
                <p className="text-sm font-medium text-foreground">
                  {m.settings_providers_list_empty_title()}
                </p>
                <p className="mt-1 text-xs leading-relaxed text-muted-foreground">
                  {m.settings_providers_list_empty_description()}
                </p>
              </div>
            ) : null}
            <div className="flex flex-col gap-0.5">
              {profiles.map((profile) => (
                <ProviderListItem
                  key={profile.profileId}
                  profile={profile}
                  selected={profile.profileId === selectedProfile?.profileId}
                  onSelect={() => setSelectedProfileId(profile.profileId)}
                />
              ))}
            </div>
          </div>
          <div className="border-t border-border p-1.5">
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="w-full justify-start"
              onClick={() => openDialog("builtin")}
            >
              <Plus className="size-4" />
              {m.settings_providers_add()}
            </Button>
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
            <span className="flex size-10 items-center justify-center rounded-lg border border-border bg-muted text-muted-foreground">
              <Badge variant="muted" className="border-0 bg-transparent px-0">
                <AgentLogo providerId="terminal" className="size-4" />
              </Badge>
            </span>
            <div>
              <p className="text-sm font-medium text-foreground">
                {m.settings_providers_detail_empty_title()}
              </p>
              <p className="mt-1 max-w-sm text-xs leading-relaxed text-muted-foreground">
                {m.settings_providers_detail_empty_description()}
              </p>
            </div>
            <div className="flex flex-wrap items-center justify-center gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={importLocal.isPending}
                onClick={() => importLocal.mutate({ dryRun: false })}
              >
                {importLocal.isPending ? (
                  <Loader2 className="size-4 animate-spin" />
                ) : (
                  <ScanLine className="size-4" />
                )}
                {m.settings_providers_import_local()}
              </Button>
              <Button type="button" size="sm" onClick={() => openDialog("builtin")}>
                <Plus className="size-4" />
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
