// SPDX-License-Identifier: AGPL-3.0-or-later

import { useId } from "react";

export interface AgentBrandMarkProps {
  readonly className?: string | undefined;
}

/**
 * Codex/OpenAI mark in the ChatGPT green used by the design brand sheet.
 * The `logos` set only ships a black variant, so the path is inlined here.
 */
export function CodexBrandMark({ className }: AgentBrandMarkProps) {
  return (
    <svg viewBox="0 0 256 256" className={className} aria-hidden="true" focusable="false">
      <path
        fill="#10a37f"
        d="M86.247 4.886A65.1 65.1 0 0 1 118.737.46c14.219 1.632 26.89 7.68 38.016 18.132c.304.288.733.405 1.141.31c15.019-3.69 29.461-2.39 43.317 3.903l.672.32l1.643.81c14.474 7.5 24.853 18.88 31.125 34.11c2.965 7.243 4.458 14.805 4.49 22.677a60.3 60.3 0 0 1-1.92 17.396c-.148.588.013 1.21.427 1.653a63.8 63.8 0 0 1 16.832 30.835c4.106 20.276-.107 38.558-12.619 54.823l-1.941 2.347a64.67 64.67 0 0 1-31.296 19.743a1.73 1.73 0 0 0-1.152 1.088c-2.72 7.85-5.45 14.548-10.528 21.246c-12.789 16.874-31.594 26.26-52.778 26.145c-16.885-.088-31.85-6.263-44.906-18.519a1.54 1.54 0 0 0-1.493-.34c-5.525 1.78-11.093 2.036-17.11 1.972a63.2 63.2 0 0 1-27.679-6.634a64.6 64.6 0 0 1-22.89-18.996c-2.166-2.87-4.31-5.568-5.878-8.757a82.6 82.6 0 0 1-5.28-13.684a65.2 65.2 0 0 1-.181-32.68a1.8 1.8 0 0 0 .085-.79a1.23 1.23 0 0 0-.394-.683a63.55 63.55 0 0 1-14.72-23.486a55.4 55.4 0 0 1-3.552-16.948a73.8 73.8 0 0 1 2.005-22.74c4.8-15.829 13.963-28.244 27.488-37.257c3.008-2.005 5.867-3.562 8.554-4.671a86 86 0 0 1 9.184-3.243c.447-.132.796-.481.928-.928A64.2 64.2 0 0 1 60.103 24.65c7.253-9.023 15.968-15.614 26.144-19.764M77.67 88.614a9.05 9.05 0 0 0-15.712 8.981l18.07 31.625l-18.006 30.376a9.056 9.056 0 0 0 15.573 9.215l20.693-34.898a9.06 9.06 0 0 0 .075-9.109zm58.09 66.556a9.056 9.056 0 0 0 0 18.079h51.711a9.056 9.056 0 0 0 0-18.09h-51.71z"
      />
    </svg>
  );
}

/** Simplified single-gradient Gemini mark from the design brand sheet. */
export function GeminiBrandMark({ className }: AgentBrandMarkProps) {
  const gradientId = `gemini-brand-${useId().replaceAll(":", "")}`;
  return (
    <svg viewBox="0 0 65 65" className={className} aria-hidden="true" focusable="false">
      <defs>
        <linearGradient
          id={gradientId}
          x1="8"
          y1="58"
          x2="56"
          y2="8"
          gradientUnits="userSpaceOnUse"
        >
          <stop offset="0" stopColor="#4893fc" />
          <stop offset=".45" stopColor="#4893fc" />
          <stop offset=".8" stopColor="#969dff" />
          <stop offset="1" stopColor="#bd99fe" />
        </linearGradient>
      </defs>
      <path
        fill={`url(#${gradientId})`}
        d="M32.447 0c.68 0 1.273.465 1.439 1.125a39 39 0 0 0 1.999 5.905q3.23 7.5 8.854 13.125q5.627 5.626 13.125 8.855a39 39 0 0 0 5.906 1.999c.66.166 1.124.758 1.124 1.438s-.464 1.273-1.125 1.439a39 39 0 0 0-5.905 1.999q-7.5 3.23-13.125 8.854q-5.625 5.627-8.854 13.125a39 39 0 0 0-2 5.906a1.485 1.485 0 0 1-1.438 1.124c-.68 0-1.272-.464-1.438-1.125a39 39 0 0 0-2-5.905q-3.227-7.5-8.854-13.125q-5.625-5.625-13.125-8.854a39 39 0 0 0-5.905-2A1.485 1.485 0 0 1 0 32.448c0-.68.465-1.272 1.125-1.438a39 39 0 0 0 5.905-2q7.5-3.228 13.125-8.854q5.626-5.624 8.855-13.125a39 39 0 0 0 1.999-5.905A1.485 1.485 0 0 1 32.447 0"
      />
    </svg>
  );
}

export function OpenCodeBrandMark({ className }: AgentBrandMarkProps) {
  return (
    <svg viewBox="0 0 256 321" className={className} aria-hidden="true" focusable="false">
      <path fill="#9a9894" d="M191.985 256.287H63.983V128.144h128.002z" />
      <path fill="#4b4846" d="M192.001 64.072H63.999v192.214h128.002zM256 320.357H0V0h256z" />
    </svg>
  );
}

/** Simplified tri-colour Antigravity mark from the design brand sheet. */
export function AntigravityBrandMark({ className }: AgentBrandMarkProps) {
  const gradientId = `antigravity-brand-${useId().replaceAll(":", "")}`;
  return (
    <svg viewBox="0 0 24 24" className={className} aria-hidden="true" focusable="false">
      <defs>
        <linearGradient
          id={gradientId}
          x1="2"
          y1="22"
          x2="22"
          y2="2"
          gradientUnits="userSpaceOnUse"
        >
          <stop offset="0" stopColor="#3186ff" />
          <stop offset=".5" stopColor="#fc413d" />
          <stop offset="1" stopColor="#fbbc04" />
        </linearGradient>
      </defs>
      <path
        fill={`url(#${gradientId})`}
        d="M21.751 22.607c1.34 1.005 3.35.335 1.508-1.508C17.73 15.74 18.904 1 12.037 1S6.342 15.74.815 21.1c-2.01 2.009.167 2.511 1.507 1.506c5.192-3.517 4.857-9.714 9.715-9.714s4.522 6.197 9.714 9.715"
      />
    </svg>
  );
}

/** Goose's official mark is black/white; use the white variant for the dark UI. */
export function GooseBrandMark({ className }: AgentBrandMarkProps) {
  return (
    <svg viewBox="0 0 24 24" className={className} aria-hidden="true" focusable="false">
      <path
        fill="#f4f4f5"
        fillRule="evenodd"
        clipRule="evenodd"
        d="M21.595 23.61c1.167-.254 2.405-.944 2.405-.944l-2.167-1.784a12.1 12.1 0 0 1-2.695-3.131a12.1 12.1 0 0 0-3.97-4.049l-.794-.462a1.12 1.12 0 0 1-.488-.815a.84.84 0 0 1 .154-.575c.413-.582 2.548-3.115 2.94-3.44c.503-.416 1.065-.762 1.586-1.159q.111-.083.221-.17l.009-.007c.167-.131.325-.272.45-.438c.453-.524.563-.988.59-1.193c-.061-.197-.244-.639-.753-1.148c.319.02.705.272 1.056.569c.235-.376.481-.773.727-1.171c.165-.266-.08-.465-.086-.471h-.001V3.22c-.007-.007-.206-.25-.471-.086c-.567.35-1.134.702-1.639 1.021c0 0-.597-.012-1.305.599a2.5 2.5 0 0 0-.438.45l-.007.009q-.087.109-.17.221c-.397.521-.743 1.083-1.16 1.587c-.323.391-2.857 2.526-3.44 2.94a.84.84 0 0 1-.574.153a1.12 1.12 0 0 1-.815-.488l-.462-.794a12.1 12.1 0 0 0-4.049-3.97a12.1 12.1 0 0 1-3.13-2.695L1.332 0S.643 1.238.39 2.405c.352.428 1.27 1.49 2.34 2.302C1.58 4.167.73 3.75.06 3.4c-.103.765-.063 1.92.043 2.816c.726.317 1.961.806 3.219 1.066c-1.006.236-2.11.278-2.961.262c.15.554.358 1.119.64 1.688q.18.395.39.77c.452.125 2.222.383 3.164.171l-2.51.897a28 28 0 0 0 2.544 2.726c2.031-1.092 2.494-1.241 4.018-2.238c-2.467 2.008-3.108 2.828-3.8 3.67l-.483.678q-.377.528-.65 1.117c-.61 1.31-1.47 4.1-1.47 4.1c-.154.486.202.842.674.674c0 0 2.79-.861 4.1-1.47q.589-.274 1.118-.65l.677-.483c.227-.187.453-.37.701-.586c0 0 1.705 2.02 3.458 3.349l.896-2.511c-.211.942.046 2.712.17 3.163q.378.212.772.392c.569.28 1.134.49 1.688.64c-.016-.853.026-1.956.261-2.962c.26 1.258.75 2.493 1.067 3.219c.895.106 2.051.146 2.816.043a74 74 0 0 1-1.308-2.67c.811 1.07 1.874 1.988 2.302 2.34h-.001z"
      />
    </svg>
  );
}

/** Cursor's official mark is black/white; use the white variant for the dark UI. */
export function CursorBrandMark({ className }: AgentBrandMarkProps) {
  return (
    <svg viewBox="0 0 24 24" className={className} aria-hidden="true" focusable="false">
      <path
        fill="#f4f4f5"
        d="M11.503.131L1.891 5.678a.84.84 0 0 0-.42.726v11.188c0 .3.162.575.42.724l9.609 5.55a1 1 0 0 0 .998 0l9.61-5.55a.84.84 0 0 0 .42-.724V6.404a.84.84 0 0 0-.42-.726L12.497.131a1.01 1.01 0 0 0-.996 0M2.657 6.338h18.55c.263 0 .43.287.297.515L12.23 22.918c-.062.107-.229.064-.229-.06V12.335a.59.59 0 0 0-.295-.51l-9.11-5.257c-.109-.063-.064-.23.061-.23"
      />
    </svg>
  );
}

/** Cline's official mark is black/white; use the white variant for the dark UI. */
export function ClineBrandMark({ className }: AgentBrandMarkProps) {
  return (
    <svg viewBox="0 0 24 24" className={className} aria-hidden="true" focusable="false">
      <path
        fill="#f4f4f5"
        d="m23.365 13.556l-1.442-2.895V8.994c0-2.764-2.218-5.002-4.954-5.002h-2.464c.178-.367.276-.779.276-1.213A2.77 2.77 0 0 0 12.018 0a2.77 2.77 0 0 0-2.763 2.779c0 .434.098.846.276 1.213H7.067c-2.736 0-4.954 2.238-4.954 5.002v1.667L.64 13.549c-.149.29-.149.636 0 .927l1.472 2.855v1.667C2.113 21.762 4.33 24 7.067 24h9.902c2.736 0 4.954-2.238 4.954-5.002V17.33l1.44-2.865c.143-.286.143-.622.002-.91m-12.854 2.36a2.27 2.27 0 0 1-2.261 2.273a2.27 2.27 0 0 1-2.261-2.273v-4.042A2.27 2.27 0 0 1 8.249 9.6a2.267 2.267 0 0 1 2.262 2.274zm7.285 0a2.27 2.27 0 0 1-2.26 2.273a2.27 2.27 0 0 1-2.262-2.273v-4.042A2.267 2.267 0 0 1 15.535 9.6a2.267 2.267 0 0 1 2.261 2.274z"
      />
    </svg>
  );
}
