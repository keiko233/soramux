// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";
import Check from "~icons/solar/check-linear";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import RefreshCw from "~icons/solar/refresh-linear";
import Search from "~icons/solar/magnifer-linear";
import Star from "~icons/solar/star-linear";
import Terminal from "~icons/solar/code-square-linear";
import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { AgentLogo } from "../../components/agent-logo";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { Input } from "../../components/ui/input";
import { Popover, PopoverContent, PopoverTrigger } from "../../components/ui/popover";
import { m } from "../../paraglide/messages.js";
import { useModelFavorites } from "./use-model-favorites";
import { usePickerShortcut } from "./use-picker-shortcut";
import { filterModels, resolveModelEffort } from "./model-picker-logic";
import type {
  FavoriteModel,
  ModelChoice,
  ModelInstance,
  ModelListEntry,
} from "./model-picker-types";

export interface ModelEffortPickerProps {
  readonly mode: "home" | "session";
  readonly instances: readonly ModelInstance[];
  readonly selected: ModelChoice;
  readonly triggerProviderName: string;
  readonly triggerProviderId: string;
  readonly triggerProvider: AgentProvider;
  readonly triggerBadge?: string | undefined;
  readonly triggerModelName: string;
  readonly triggerEffortName: string | undefined;
  readonly onSelect: (choice: ModelChoice) => void;
  readonly onActivateInstance?: (providerId: string, profileId: string) => void;
  readonly disabled?: boolean;
  readonly loading?: boolean;
  readonly authHint?: string | undefined;
  readonly emptyHint?: string | undefined;
  readonly onRefresh?: (() => void) | undefined;
  readonly refreshing?: boolean;
  readonly terminalEntry?:
    | {
        readonly active: boolean;
        readonly onSelect: () => void;
      }
    | undefined;
  readonly customEntry?:
    | {
        readonly active: boolean;
        readonly onSelect: () => void;
      }
    | undefined;
  readonly customCommandEditor?:
    | {
        readonly value: string;
        readonly onChange: (value: string) => void;
        readonly label: string;
        readonly placeholder: string;
        readonly hint: string;
      }
    | undefined;
  readonly customModelEditor?:
    | {
        readonly value: string;
        readonly onChange: (value: string) => void;
        readonly label: string;
        readonly placeholder: string;
        readonly hint: string;
        readonly invalid: boolean;
        readonly invalidMessage: string;
      }
    | undefined;
}

function instanceKey(instance: Pick<ModelInstance, "providerId" | "profileId">): string {
  return `${instance.providerId}\u0000${instance.profileId}`;
}

function choiceKey(choice: Pick<ModelChoice, "providerId" | "profileId" | "modelId">): string {
  return `${choice.providerId}\u0000${choice.profileId}\u0000${choice.modelId}`;
}

function favoriteRow(favorite: FavoriteModel): ModelListEntry {
  return {
    providerId: favorite.providerId,
    provider: favorite.provider,
    providerName: favorite.providerName,
    profileId: favorite.profileId,
    profileName: favorite.profileName,
    badge: favorite.badge,
    modelId: favorite.modelId,
    modelName: favorite.modelName,
    modelShortName: favorite.modelName,
    description: "",
    efforts: [],
    defaultEffort: favorite.effort,
  };
}

function RailTile({
  label,
  active,
  selected,
  onClick,
  children,
  title,
}: {
  readonly label: string;
  readonly active: boolean;
  readonly selected: boolean;
  readonly onClick: () => void;
  readonly children: React.ReactNode;
  readonly title?: string;
}) {
  return (
    <button
      type="button"
      aria-label={label}
      aria-pressed={selected}
      title={title ?? label}
      onClick={onClick}
      className={cn(
        "relative flex size-9 items-center justify-center rounded-lg transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
        selected ? "bg-secondary text-foreground" : "text-muted-foreground hover:bg-muted",
        !active && "opacity-80",
      )}
    >
      {selected ? (
        <span
          aria-hidden="true"
          className="absolute inset-y-1.5 -left-1.5 w-0.5 rounded-full bg-primary"
        />
      ) : null}
      {children}
    </button>
  );
}

function Badge({ text }: { readonly text: string | undefined }) {
  return text === undefined ? null : (
    <span className="absolute -right-1 -bottom-1 flex h-3 min-w-3 items-center justify-center rounded-full border border-popover bg-foreground px-0.5 text-[7px] leading-none font-semibold text-background">
      {text}
    </span>
  );
}

function ProviderInstanceIcon({
  instance,
  showBadge,
}: {
  readonly instance: Pick<ModelInstance, "provider" | "providerId" | "badge">;
  readonly showBadge: boolean;
}) {
  return (
    <span className="relative flex size-6 items-center justify-center">
      <AgentLogo provider={instance.provider} providerId={instance.providerId} className="size-5" />
      {showBadge ? <Badge text={instance.badge} /> : null}
    </span>
  );
}

/** Full three-column model / account / thinking-level picker. */
export function ModelEffortPicker({
  mode,
  instances,
  selected,
  triggerProviderName,
  triggerProviderId,
  triggerProvider,
  triggerBadge,
  triggerModelName,
  triggerEffortName,
  onSelect,
  onActivateInstance,
  disabled = false,
  loading = false,
  authHint,
  emptyHint,
  onRefresh,
  refreshing = false,
  terminalEntry,
  customEntry,
  customCommandEditor,
  customModelEditor,
}: ModelEffortPickerProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [rail, setRail] = useState<string>(() => instanceKey(selected));
  const [previewModel, setPreviewModel] = useState<string | undefined>(undefined);
  const [highlighted, setHighlighted] = useState(0);
  const searchRef = useRef<HTMLInputElement>(null);
  const favorites = useModelFavorites();

  const showFavoritesRail = mode === "home";
  const railInstances = showFavoritesRail ? instances : instances.slice(0, 1);
  const isCustomEntryActive = customEntry?.active === true;
  const selectedInstanceKey = instanceKey(selected);
  const activeInstance = instances.find(
    (instance) => instanceKey(instance) === selectedInstanceKey,
  );
  const visibleModels = useMemo(() => {
    if (isCustomEntryActive) {
      return [];
    }
    if (showFavoritesRail && rail === "__favorites__") {
      const allModels = instances.flatMap((instance) => instance.models);
      return filterModels(
        favorites.favorites.map((favorite) => {
          const live = allModels.find(
            (model) =>
              model.providerId === favorite.providerId &&
              model.profileId === favorite.profileId &&
              model.modelId === favorite.modelId,
          );
          return live ?? favoriteRow(favorite);
        }),
        query,
      );
    }
    const scoped = instances
      .filter((instance) => instanceKey(instance) === rail)
      .flatMap((instance) => instance.models);
    return filterModels(scoped, query);
  }, [favorites.favorites, instances, isCustomEntryActive, query, rail, showFavoritesRail]);

  const selectedModel = activeInstance?.models.find((model) => model.modelId === selected.modelId);
  const previewEntry = useMemo(() => {
    if (previewModel !== undefined) {
      return visibleModels.find((entry) => choiceKey(entry) === previewModel);
    }
    return selectedModel;
  }, [previewModel, selectedModel, visibleModels]);

  useEffect(() => {
    if (open) {
      const timer = globalThis.setTimeout(() => searchRef.current?.focus(), 0);
      return () => globalThis.clearTimeout(timer);
    }
    return undefined;
  }, [open]);

  const handleOpenChange = (next: boolean) => {
    setOpen(next);
    if (next) {
      setRail(instanceKey(selected));
      setPreviewModel(undefined);
      setHighlighted(0);
    }
  };

  const openPicker = useCallback(() => {
    setOpen(true);
  }, []);
  usePickerShortcut(openPicker);

  const choose = (entry: ModelListEntry, effort: string | undefined) => {
    const sameModel =
      entry.providerId === selected.providerId &&
      entry.profileId === selected.profileId &&
      entry.modelId === selected.modelId;
    const resolvedEffort =
      effort ??
      (entry.efforts.length === 0
        ? entry.defaultEffort
        : resolveModelEffort(entry, sameModel ? selected.effort : ""));
    onSelect({
      providerId: entry.providerId,
      profileId: entry.profileId,
      modelId: entry.modelId,
      effort: resolvedEffort,
    });
  };

  const onSearchKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    const activeIndex =
      visibleModels.length === 0 ? 0 : Math.min(highlighted, visibleModels.length - 1);
    const moveHighlight = (next: number) => {
      const bounded = Math.min(visibleModels.length - 1, Math.max(0, next));
      setHighlighted(bounded);
      const entry = visibleModels[bounded];
      setPreviewModel(entry === undefined ? undefined : choiceKey(entry));
    };
    if (event.key === "ArrowDown") {
      event.preventDefault();
      moveHighlight(activeIndex + 1);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      moveHighlight(activeIndex - 1);
    } else if (event.key === "Enter") {
      event.preventDefault();
      const entry = visibleModels[activeIndex];
      if (entry !== undefined) {
        choose(entry, undefined);
        setOpen(false);
      }
    } else if (event.key === "Escape") {
      event.preventDefault();
      setOpen(false);
    } else if (event.key === "Tab") {
      setPreviewModel(undefined);
    }
  };

  const refreshingNow = refreshing;
  const refresh = () => {
    if (onRefresh === undefined) {
      return;
    }
    onRefresh();
  };

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      <PopoverTrigger asChild>
        <button
          type="button"
          disabled={disabled}
          aria-haspopup="dialog"
          aria-expanded={open}
          aria-label={m.composer_choose_agent_model_effort()}
          aria-keyshortcuts="Meta+Shift+M Control+Shift+M"
          title={m.composer_choose_agent_model_effort()}
          className="inline-flex h-7 max-w-full items-center gap-1.5 rounded-md px-2 pl-1.5 text-xs text-foreground/90 transition-colors hover:bg-muted hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none disabled:pointer-events-none disabled:opacity-60"
        >
          <span className="relative flex items-center">
            <AgentLogo provider={triggerProvider} providerId={triggerProviderId} />
            {triggerBadge === undefined ? null : <Badge text={triggerBadge} />}
          </span>
          <span className="max-w-40 truncate">{triggerModelName || triggerProviderName}</span>
          {triggerEffortName !== undefined ? (
            <>
              <span className="text-muted-foreground/50">·</span>
              <span className="truncate text-muted-foreground">{triggerEffortName}</span>
            </>
          ) : null}
          <ChevronDown className="size-3.5 shrink-0 text-muted-foreground" />
        </button>
      </PopoverTrigger>
      <PopoverContent
        align="start"
        sideOffset={8}
        aria-label={m.composer_choose_agent_model_effort()}
        className="w-[min(94vw,720px)] overflow-hidden p-0"
      >
        <div className="flex h-[min(70vh,380px)]">
          {showFavoritesRail ? (
            <div className="flex w-11 shrink-0 flex-col items-center gap-1 border-r border-border py-1.5">
              <RailTile
                label={m.model_picker_favorites()}
                active={rail === "__favorites__"}
                selected={rail === "__favorites__"}
                onClick={() => {
                  setRail("__favorites__");
                  setHighlighted(0);
                }}
              >
                <Star className="size-4 fill-current" />
              </RailTile>
              <span className="my-0.5 h-px w-6 bg-border" aria-hidden="true" />
              <div className="flex min-h-0 flex-1 flex-col items-center gap-1 overflow-y-auto">
                {railInstances.map((instance) => {
                  const key = instanceKey(instance);
                  const isSelected = key === rail;
                  return (
                    <RailTile
                      key={key}
                      label={m.model_picker_instance_aria({
                        provider: instance.providerName,
                        profile: instance.profileName || m.composer_default_profile(),
                      })}
                      active={
                        instance.providerId === selected.providerId &&
                        instance.profileId === selected.profileId
                      }
                      selected={isSelected}
                      onClick={() => {
                        setRail(key);
                        setHighlighted(0);
                        onActivateInstance?.(instance.providerId, instance.profileId);
                      }}
                      title={
                        instance.authRequired
                          ? `${instance.providerName} · ${m.composer_sign_in_hint()}`
                          : instance.installHint.length > 0
                            ? `${instance.providerName} · ${instance.installHint}`
                            : instance.providerName
                      }
                    >
                      <ProviderInstanceIcon
                        instance={instance}
                        showBadge={instance.badge !== undefined}
                      />
                    </RailTile>
                  );
                })}
              </div>
              {customEntry !== undefined ? (
                <RailTile
                  label={m.composer_custom_command()}
                  active={customEntry.active}
                  selected={false}
                  onClick={customEntry.onSelect}
                >
                  <Terminal className="size-4" />
                </RailTile>
              ) : null}
              {terminalEntry !== undefined ? (
                <RailTile
                  label={m.composer_transport_terminal()}
                  active={terminalEntry.active}
                  selected={false}
                  onClick={terminalEntry.onSelect}
                >
                  <span className="font-mono text-[11px]">&gt;_</span>
                </RailTile>
              ) : null}
            </div>
          ) : null}

          <div className="flex min-w-0 flex-1 flex-col border-r border-border">
            <div className="flex items-center gap-1.5 border-b border-border px-2 py-1.5">
              <Search className="size-3.5 shrink-0 text-muted-foreground/70" aria-hidden="true" />
              <Input
                ref={searchRef}
                value={query}
                onChange={(event) => {
                  setQuery(event.target.value);
                  setHighlighted(0);
                }}
                onKeyDown={onSearchKeyDown}
                aria-label={m.model_picker_search_aria()}
                placeholder={m.model_picker_search_placeholder()}
                className="h-7 border-0 bg-transparent px-0 text-xs shadow-none focus-visible:ring-0 dark:bg-transparent"
              />
              <button
                type="button"
                aria-label={m.composer_refresh_agent_capabilities()}
                title={m.composer_refresh_agent_capabilities()}
                disabled={onRefresh === undefined || refreshingNow}
                onClick={refresh}
                className="flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-muted hover:text-foreground disabled:opacity-40"
              >
                {refreshingNow ? (
                  <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
                ) : (
                  <RefreshCw className="size-3.5" aria-hidden="true" />
                )}
              </button>
            </div>

            <div
              role="listbox"
              aria-label={m.model_picker_model_list_aria()}
              className="min-h-0 flex-1 overflow-y-auto p-1"
            >
              {isCustomEntryActive && customCommandEditor !== undefined ? (
                <div className="flex flex-col gap-2 p-2">
                  <label
                    htmlFor="model-picker-custom-command"
                    className="text-[11px] font-medium text-muted-foreground"
                  >
                    {customCommandEditor.label}
                  </label>
                  <Input
                    id="model-picker-custom-command"
                    value={customCommandEditor.value}
                    onChange={(event) => customCommandEditor.onChange(event.target.value)}
                    placeholder={customCommandEditor.placeholder}
                    className="h-8 font-mono text-xs"
                  />
                  <p className="text-xs leading-relaxed text-muted-foreground">
                    {customCommandEditor.hint}
                  </p>
                </div>
              ) : loading ? (
                <p className="px-2 py-4 text-xs text-muted-foreground">
                  {m.composer_loading_capabilities()}
                </p>
              ) : visibleModels.length === 0 ? (
                <p className="px-2 py-4 text-xs text-muted-foreground">
                  {showFavoritesRail && rail === "__favorites__"
                    ? m.model_picker_no_favorites()
                    : (emptyHint ?? m.model_picker_no_models())}
                </p>
              ) : (
                visibleModels.map((entry, index) => {
                  const key = choiceKey(entry);
                  const isCurrent =
                    entry.providerId === selected.providerId &&
                    entry.profileId === selected.profileId &&
                    entry.modelId === selected.modelId;
                  const starred = favorites.isSaved(entry);
                  const liveEntry = instances
                    .flatMap((instance) => instance.models)
                    .find((model) => choiceKey(model) === key);
                  const hasEfforts =
                    liveEntry !== undefined &&
                    liveEntry.efforts.length > 0 &&
                    entry.providerId === selected.providerId &&
                    entry.profileId === selected.profileId &&
                    entry.modelId === selected.modelId;
                  return (
                    <div
                      key={`${key}-${index}`}
                      role="option"
                      aria-selected={isCurrent}
                      aria-current={hasEfforts ? "true" : undefined}
                      tabIndex={-1}
                      onMouseEnter={() => setPreviewModel(key)}
                      onMouseLeave={() => setPreviewModel(undefined)}
                      onFocus={() => setPreviewModel(key)}
                      className={cn(
                        "group flex items-center gap-2 rounded-md px-1.5 py-1.5 transition-colors",
                        index === highlighted && "bg-muted/70",
                        isCurrent && "bg-muted",
                      )}
                    >
                      <button
                        type="button"
                        onClick={() => {
                          const preferred =
                            rail === "__favorites__"
                              ? favorites.favorites.find((favorite) => choiceKey(favorite) === key)
                                  ?.effort
                              : undefined;
                          choose(entry, preferred);
                          setOpen(false);
                        }}
                        className="flex min-w-0 flex-1 items-center gap-2 text-left focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
                      >
                        <ProviderInstanceIcon
                          instance={entry}
                          showBadge={entry.badge !== undefined}
                        />
                        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                          <span className="truncate text-[13px] text-foreground">
                            {entry.modelName}
                          </span>
                          {entry.description.length > 0 ? (
                            <span
                              className="truncate text-[11px] text-muted-foreground"
                              title={entry.description}
                            >
                              {entry.description}
                            </span>
                          ) : null}
                        </span>
                      </button>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        aria-label={
                          starred ? m.model_picker_favorite_remove() : m.model_picker_favorite_add()
                        }
                        title={
                          starred ? m.model_picker_favorite_remove() : m.model_picker_favorite_add()
                        }
                        onClick={(event) => {
                          event.stopPropagation();
                          favorites.toggle(entry, selected.effort);
                        }}
                        className={cn(
                          "text-muted-foreground/50 opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100",
                          starred && "text-warning opacity-100",
                        )}
                      >
                        <Star className={cn("size-3.5", starred && "fill-current")} />
                      </Button>
                      {isCurrent ? (
                        <Check className="size-3.5 shrink-0 text-foreground" aria-hidden="true" />
                      ) : (
                        <span className="size-3.5 shrink-0" aria-hidden="true" />
                      )}
                    </div>
                  );
                })
              )}
              {customModelEditor !== undefined && !isCustomEntryActive ? (
                <div className="mt-1 border-t border-border px-2 pt-2 pb-1">
                  <label
                    htmlFor="model-picker-custom-model"
                    className="text-[11px] font-medium text-muted-foreground"
                  >
                    {customModelEditor.label}
                  </label>
                  <Input
                    id="model-picker-custom-model"
                    value={customModelEditor.value}
                    onChange={(event) => customModelEditor.onChange(event.target.value)}
                    placeholder={customModelEditor.placeholder}
                    aria-invalid={customModelEditor.invalid}
                    className="mt-1 h-8 font-mono text-xs"
                  />
                  <p
                    role={customModelEditor.invalid ? "alert" : undefined}
                    className={cn(
                      "mt-1 text-xs",
                      customModelEditor.invalid ? "text-destructive" : "text-muted-foreground",
                    )}
                  >
                    {customModelEditor.invalid
                      ? customModelEditor.invalidMessage
                      : customModelEditor.hint}
                  </p>
                </div>
              ) : null}
            </div>
          </div>

          <div className="flex w-[184px] shrink-0 flex-col">
            <div className="flex items-center justify-between gap-2 border-b border-border px-3 py-2">
              <span className="text-[11px] font-medium text-muted-foreground">
                {m.model_picker_thinking_level()}
              </span>
              <span className="max-w-20 truncate text-[11px] text-muted-foreground/80">
                {isCustomEntryActive ? "" : (previewEntry?.modelShortName ?? "")}
              </span>
            </div>
            <div
              role="listbox"
              aria-label={m.model_picker_efforts_aria()}
              className="min-h-0 flex-1 overflow-y-auto p-1"
            >
              {isCustomEntryActive ? null : previewEntry === undefined ||
                previewEntry.efforts.length === 0 ? (
                <p className="px-2 py-3 text-[11px] text-muted-foreground/70">
                  {m.model_picker_default_reasoning()}
                </p>
              ) : (
                previewEntry.efforts.map((effort) => {
                  const isChosen =
                    previewEntry.providerId === selected.providerId &&
                    previewEntry.profileId === selected.profileId &&
                    previewEntry.modelId === selected.modelId &&
                    effort.id === selected.effort;
                  return (
                    <button
                      key={effort.id}
                      type="button"
                      role="option"
                      aria-selected={isChosen}
                      title={effort.description.length > 0 ? effort.description : effort.name}
                      onClick={() => choose(previewEntry, effort.id)}
                      className={cn(
                        "flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                        isChosen ? "bg-muted text-foreground" : "hover:bg-muted/70",
                      )}
                    >
                      <span className="min-w-0 flex-1 truncate">{effort.name}</span>
                      {isChosen ? <Check className="size-3.5 shrink-0" aria-hidden="true" /> : null}
                    </button>
                  );
                })
              )}
            </div>
            {authHint !== undefined ? (
              <p className="border-t border-border px-3 py-2 text-[10px] leading-relaxed text-muted-foreground">
                {authHint}
              </p>
            ) : null}
          </div>
        </div>
      </PopoverContent>
    </Popover>
  );
}
