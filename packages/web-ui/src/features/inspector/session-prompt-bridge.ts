// SPDX-License-Identifier: AGPL-3.0-or-later

import { createContext, createElement, useContext, type ReactNode } from "react";

export type SessionPromptDispatch = (sessionId: string, text: string) => boolean;

const SessionPromptDispatchContext = createContext<SessionPromptDispatch | undefined>(undefined);

export interface SessionPromptProviderProps {
  readonly dispatch: SessionPromptDispatch;
  readonly children?: ReactNode;
}

/**
 * Provides an in-window prompt sender for `ChangesPanel` instances rendered
 * directly inside the Main window's `DockWorkspace`. It deliberately returns a
 * boolean: a `false` result tells the panel to fall back to
 * `postInspectorPrompt` for `window.open` pop-outs and legacy iframes.
 */
export function SessionPromptProvider({ dispatch, children }: SessionPromptProviderProps) {
  return createElement(SessionPromptDispatchContext.Provider, { value: dispatch }, children);
}

/**
 * Returns the nearest in-window prompt dispatcher, or a no-op sender when the
 * panel is hosted in a child window/iframe without a local provider.
 */
export function useSessionPromptDispatch(): SessionPromptDispatch {
  const dispatch = useContext(SessionPromptDispatchContext);
  return dispatch ?? (() => false);
}
