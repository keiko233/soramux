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
import { Kbd } from "../../components/ui/kbd";
import { Popover, PopoverContent, PopoverTrigger } from "../../components/ui/popover";
import { m } from "../../paraglide/messages.js";
import { useModelFavorites } from "./use-model-favorites";
import { usePickerShortcut } from "./use-picker-shortcut";
import { compactModelName, filterModels, resolveModelEffort } from "./model-picker-logic";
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
  /** `agent` renders a provider chip, `model` a model·effort chip, `combined` both. */
  readonly triggerVariant?: "combined" | "agent" | "model";
  readonly enableShortcut?: boolean;
  readonly showFavorites?: boolean;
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

function MenuLabel({ children }: { readonly children: React.ReactNode }) {
  return (
    <div className="px-2 pt-2 pb-1 text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase">
      {children}
    </div>
  );
}

function AgentRow({
  selected,
  label,
  detail,
  onClick,
  children,
}: {
  readonly selected: boolean;
  readonly label: string;
  readonly detail: string;
  readonly onClick: () => void;
  readonly children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      aria-label={detail.length > 0 ? `${label} · ${detail}` : label}
      aria-pressed={selected}
      onClick={onClick}
      className={cn(
        "flex min-h-7 w-full items-center gap-2 px-2 text-left text-[13px] text-foreground transition-colors hover:bg-s4 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
        selected && "bg-s4",
      )}
    >
      {children}
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate">{label}</span>
        {detail.length > 0 ? (
          <span className="truncate text-[11px] leading-4 text-tx3">{detail}</span>
        ) : null}
      </span>
      {selected ? <Check className="size-3.5 shrink-0" aria-hidden="true" /> : null}
    </button>
  );
}

/** Full three-column agent / model / effort picker. */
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
  triggerVariant = "combined",
  enableShortcut = true,
  showFavorites = true,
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

  const showAgentColumn = mode === "home";
  const showFavoritesRail = mode === "home" && showFavorites;
  const railInstances = instances;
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
  const railInstance = instances.find((instance) => instanceKey(instance) === rail);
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
  usePickerShortcut(enableShortcut ? openPicker : noop);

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
          aria-label={
            triggerVariant === "agent"
              ? m.composer_select_agent()
              : m.composer_choose_agent_model_effort()
          }
          aria-keyshortcuts={enableShortcut ? "Meta+Shift+M Control+Shift+M" : undefined}
          title={
            triggerVariant === "agent"
              ? m.composer_select_agent()
              : triggerVariant === "combined"
                ? [triggerProviderName, triggerModelName, triggerEffortName]
                    .filter((part) => part !== undefined && part.length > 0)
                    .join(" · ")
                : m.composer_choose_agent_model_effort()
          }
          className={cn(
            "inline-flex h-6 max-w-full items-center gap-1.5 px-2 text-xs font-medium whitespace-nowrap transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:pointer-events-none disabled:opacity-50",
            triggerVariant !== "model"
              ? "bg-s3 text-foreground hover:bg-s4"
              : "bg-s2 text-tx2 hover:bg-s3 hover:text-foreground",
          )}
        >
          {triggerVariant !== "model" ? (
            <span className="relative flex items-center">
              <AgentLogo provider={triggerProvider} providerId={triggerProviderId} />
              {triggerBadge === undefined ? null : (
                <span className="absolute -right-1 -bottom-1 flex h-3 min-w-3 items-center justify-center bg-ac px-0.5 text-[7px] leading-none font-semibold text-ac-ink">
                  {triggerBadge}
                </span>
              )}
            </span>
          ) : null}
          {triggerVariant === "agent" ? (
            <span className="max-w-40 truncate">{triggerProviderName}</span>
          ) : (
            <>
              <span className="max-w-40 truncate">
                {compactModelName(triggerModelName) || triggerProviderName}
              </span>
              {triggerEffortName !== undefined ? (
                <>
                  <span className="text-tx3">·</span>
                  <span className="truncate">{triggerEffortName}</span>
                </>
              ) : null}
            </>
          )}
          <ChevronDown className="size-3 shrink-0 text-tx3" />
        </button>
      </PopoverTrigger>
      <PopoverContent
        align="start"
        sideOffset={8}
        aria-label={m.composer_choose_agent_model_effort()}
        className={cn(
          "overflow-hidden border-0 bg-s2 p-0 shadow-soft",
          showAgentColumn ? "w-[min(94vw,780px)]" : "w-[min(94vw,520px)]",
        )}
      >
        <div className="flex h-[min(70vh,430px)]">
          {showAgentColumn ? (
            <div className="flex w-56 shrink-0 flex-col border-r border-bg">
              <MenuLabel>{m.composer_agent()}</MenuLabel>
              <div className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-1.5">
                {showFavoritesRail ? (
                  <AgentRow
                    selected={rail === "__favorites__"}
                    label={m.model_picker_favorites()}
                    detail=""
                    onClick={() => {
                      setRail("__favorites__");
                      setHighlighted(0);
                      setPreviewModel(undefined);
                    }}
                  >
                    <span className="flex size-5 shrink-0 items-center justify-center bg-s3 text-tx2">
                      <Star className="size-3.5 fill-current" />
                    </span>
                  </AgentRow>
                ) : null}
                {railInstances.map((instance) => {
                  const key = instanceKey(instance);
                  // The account is only a useful sub-label when the agent has several.
                  const multiAccount =
                    railInstances.filter(
                      (other) => other.providerId === instance.providerId && other.profileId !== "",
                    ).length > 1;
                  const isSelected = key === rail;
                  return (
                    <AgentRow
                      key={key}
                      selected={isSelected}
                      label={instance.providerName}
                      detail={
                        multiAccount && instance.profileName.length > 0
                          ? instance.profileName
                          : instance.authRequired
                            ? m.composer_sign_in_hint()
                            : instance.installHint.length > 0
                              ? instance.installHint
                              : ""
                      }
                      onClick={() => {
                        setRail(key);
                        setHighlighted(0);
                        setPreviewModel(undefined);
                        onActivateInstance?.(instance.providerId, instance.profileId);
                      }}
                    >
                      <span className="flex size-5 shrink-0 items-center justify-center bg-s3">
                        <AgentLogo
                          provider={instance.provider}
                          providerId={instance.providerId}
                          className="size-4"
                        />
                      </span>
                    </AgentRow>
                  );
                })}
              </div>
              <div className="mx-1.5 my-1 h-px shrink-0 bg-s1" aria-hidden="true" />
              <div className="flex shrink-0 flex-col px-1.5 pb-1.5">
                {customEntry !== undefined ? (
                  <AgentRow
                    selected={customEntry.active}
                    label={m.composer_custom_command()}
                    detail=""
                    onClick={customEntry.onSelect}
                  >
                    <span className="flex size-5 shrink-0 items-center justify-center bg-s3 text-tx2">
                      <Terminal className="size-3.5" />
                    </span>
                  </AgentRow>
                ) : null}
                {terminalEntry !== undefined ? (
                  <AgentRow
                    selected={terminalEntry.active}
                    label={m.composer_transport_terminal()}
                    detail=""
                    onClick={terminalEntry.onSelect}
                  >
                    <span className="flex size-5 shrink-0 items-center justify-center bg-s3 font-mono text-[10px] text-tx2">
                      &gt;_
                    </span>
                  </AgentRow>
                ) : null}
              </div>
            </div>
          ) : null}

          <div className="flex min-w-0 flex-1 flex-col border-r border-bg">
            <div className="flex h-9 shrink-0 items-center gap-2 bg-s1 px-2 focus-within:bg-s2 focus-within:shadow-[inset_0_-2px_0_var(--ac)]">
              <Search className="size-3.5 shrink-0 text-tx3" aria-hidden="true" />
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
                className="h-7 flex-1 border-0 bg-transparent px-0 text-xs shadow-none focus-visible:bg-transparent focus-visible:shadow-none focus-visible:ring-0 dark:bg-transparent"
              />
              <button
                type="button"
                aria-label={m.composer_refresh_agent_capabilities()}
                title={m.composer_refresh_agent_capabilities()}
                disabled={onRefresh === undefined || refreshing}
                onClick={refresh}
                className="flex size-6 shrink-0 items-center justify-center text-tx3 transition-colors hover:bg-s3 hover:text-foreground disabled:opacity-40"
              >
                {refreshing ? (
                  <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
                ) : (
                  <RefreshCw className="size-3.5" aria-hidden="true" />
                )}
              </button>
            </div>

            <div
              role="listbox"
              aria-label={m.model_picker_model_list_aria()}
              className="min-h-0 flex-1 overflow-y-auto p-1.5"
            >
              {isCustomEntryActive && customCommandEditor !== undefined ? (
                <div className="flex flex-col gap-2 p-2">
                  <label
                    htmlFor="model-picker-custom-command"
                    className="text-[11px] font-medium text-tx3"
                  >
                    {customCommandEditor.label}
                  </label>
                  <Input
                    id="model-picker-custom-command"
                    value={customCommandEditor.value}
                    onChange={(event) => customCommandEditor.onChange(event.target.value)}
                    placeholder={customCommandEditor.placeholder}
                    className="h-7 bg-s2 font-mono text-xs"
                  />
                  <p className="text-xs leading-relaxed text-tx3">{customCommandEditor.hint}</p>
                </div>
              ) : loading ? (
                <p className="px-2 py-4 text-xs text-tx3">{m.composer_loading_capabilities()}</p>
              ) : visibleModels.length === 0 ? (
                <p className="px-2 py-4 text-xs text-tx3">
                  {showFavoritesRail && rail === "__favorites__"
                    ? m.model_picker_no_favorites()
                    : (emptyHint ?? m.model_picker_no_models())}
                </p>
              ) : (
                <>
                  {rail !== "__favorites__" ? (
                    <div
                      role="option"
                      aria-selected={selected.modelId === ""}
                      tabIndex={-1}
                      onMouseEnter={() => setPreviewModel(undefined)}
                      className={cn(
                        "group flex min-h-10 w-full items-center gap-2 px-2 text-left text-[13px] text-foreground transition-colors hover:bg-s4",
                        selected.modelId === "" && "bg-s4",
                      )}
                    >
                      <button
                        type="button"
                        onClick={() => {
                          onSelect({
                            providerId: railInstance?.providerId ?? selected.providerId,
                            profileId: railInstance?.profileId ?? selected.profileId,
                            modelId: "",
                            effort: "",
                          });
                          setOpen(false);
                        }}
                        className="flex min-w-0 flex-1 flex-col text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                      >
                        <span className="truncate">{m.composer_agent_default()}</span>
                        <span className="truncate text-[11px] leading-4 text-tx3">
                          {m.composer_agent_default_helper()}
                        </span>
                      </button>
                      {selected.modelId === "" ? (
                        <Check className="size-3.5 shrink-0" aria-hidden="true" />
                      ) : null}
                    </div>
                  ) : (
                    <MenuLabel>{m.model_picker_favorites()}</MenuLabel>
                  )}
                  {visibleModels.map((entry, index) => {
                    const key = choiceKey(entry);
                    const isCurrent =
                      entry.providerId === selected.providerId &&
                      entry.profileId === selected.profileId &&
                      entry.modelId === selected.modelId;
                    const starred = favorites.isSaved(entry);
                    return (
                      <div
                        key={`${key}-${index}`}
                        role="option"
                        aria-selected={isCurrent}
                        tabIndex={-1}
                        onMouseEnter={() => setPreviewModel(key)}
                        onMouseLeave={() => setPreviewModel(undefined)}
                        onFocus={() => setPreviewModel(key)}
                        className={cn(
                          "group flex min-h-7 items-center gap-2 px-2 text-[13px] transition-colors",
                          isCurrent && "bg-s3",
                          index === highlighted && "bg-s4",
                        )}
                      >
                        <button
                          type="button"
                          onClick={() => {
                            const preferred =
                              rail === "__favorites__"
                                ? favorites.favorites.find(
                                    (favorite) => choiceKey(favorite) === key,
                                  )?.effort
                                : undefined;
                            choose(entry, preferred);
                            setOpen(false);
                          }}
                          className="flex min-w-0 flex-1 items-center gap-2 text-left focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                        >
                          <span
                            className={cn(
                              "min-w-0 flex-1 truncate text-foreground",
                              isCurrent && "font-medium",
                            )}
                            title={entry.description.length > 0 ? entry.description : undefined}
                          >
                            {entry.modelName}
                          </span>
                        </button>
                        {showFavorites ? (
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-xs"
                            aria-label={
                              starred
                                ? m.model_picker_favorite_remove()
                                : m.model_picker_favorite_add()
                            }
                            title={
                              starred
                                ? m.model_picker_favorite_remove()
                                : m.model_picker_favorite_add()
                            }
                            onClick={(event) => {
                              event.stopPropagation();
                              favorites.toggle(entry, selected.effort);
                            }}
                            className={cn(
                              "size-5 text-tx3 opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100",
                              starred && "text-warn opacity-100",
                            )}
                          >
                            <Star className={cn("size-3.5", starred && "fill-current")} />
                          </Button>
                        ) : null}
                        {index === highlighted ? <Kbd>⏎</Kbd> : null}
                        {isCurrent ? (
                          <Check className="size-3.5 shrink-0" aria-hidden="true" />
                        ) : (
                          <span className="size-3.5 shrink-0" aria-hidden="true" />
                        )}
                      </div>
                    );
                  })}
                </>
              )}
            </div>

            {customModelEditor !== undefined && !isCustomEntryActive ? (
              <div className="shrink-0 border-t border-bg p-2">
                <label
                  htmlFor="model-picker-custom-model"
                  className="text-[11px] font-medium text-tx3"
                >
                  {customModelEditor.label}
                </label>
                <Input
                  id="model-picker-custom-model"
                  value={customModelEditor.value}
                  onChange={(event) => customModelEditor.onChange(event.target.value)}
                  placeholder={customModelEditor.placeholder}
                  aria-invalid={customModelEditor.invalid}
                  className="mt-1 h-7 bg-s2 font-mono text-xs"
                />
                <p
                  role={customModelEditor.invalid ? "alert" : undefined}
                  className={cn(
                    "mt-1 text-[11px] leading-4",
                    customModelEditor.invalid ? "text-err" : "text-tx3",
                  )}
                >
                  {customModelEditor.invalid
                    ? customModelEditor.invalidMessage
                    : customModelEditor.hint}
                </p>
              </div>
            ) : null}
          </div>

          <div className="flex w-44 shrink-0 flex-col">
            <div className="flex items-center justify-between gap-2 px-2 pt-2 pb-1">
              <span className="text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase">
                {m.model_picker_thinking_level()}
              </span>
              <span className="max-w-16 truncate text-[11px] text-tx3">
                {isCustomEntryActive ? "" : (previewEntry?.modelShortName ?? "")}
              </span>
            </div>
            <div
              role="listbox"
              aria-label={m.model_picker_efforts_aria()}
              className="min-h-0 flex-1 overflow-y-auto p-1.5"
            >
              {isCustomEntryActive ? null : previewEntry === undefined ||
                previewEntry.efforts.length === 0 ? (
                <p className="px-2 py-3 text-[11px] leading-4 text-tx3">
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
                      onClick={() => {
                        choose(previewEntry, effort.id);
                        setOpen(false);
                      }}
                      className={cn(
                        "flex min-h-7 w-full items-center gap-2 px-2 text-left text-xs text-foreground transition-colors hover:bg-s4 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
                        isChosen && "bg-s4",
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
              <p className="border-t border-bg px-2 py-2 text-[11px] leading-4 text-tx3">
                {authHint}
              </p>
            ) : null}
          </div>
        </div>
      </PopoverContent>
    </Popover>
  );
}

function noop(): void {}
