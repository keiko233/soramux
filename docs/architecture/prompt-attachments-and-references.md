# Prompt Attachments, Inline References & Workspace Mentions

> Status: Implemented · Related: [ADR 0006](../adr/0006-acp-native-agent-integration.md), [T3 Code UX Alignment](./t3code-ux-and-orchestration.md), [acp-integration.md](../protocols/acp-integration.md), [frontend-style.md](../standards/frontend-style.md)

This specification describes how `soramux` carries files and images from the Web UI into an
ACP prompt, how the daemon preserves them as immutable, restart-safe attachments, and how inline
references (`[Image: …; ref=att_…]`, `[File: …; ref=att_…]`, `@relative/path`) stay unambiguous
for every agent — including agents that run inside OCI, Apple Container, or WSL sandboxes.

The design mirrors T3 Code's composer ergonomics (paste/drop, `+` button, inline pills, `@`
mentions) while keeping soramux's invariants: ACP-native content blocks, zero hand-rolled
JSON-RPC, exactly one network boundary (ConnectRPC over UDS / named pipe), and a pure
`soramux-core`.

---

## 1. Scope & Invariants

1. **ACP-native delivery.** Attachments are delivered as standard ACP v1 `ContentBlock`s:
   `Image` when the agent advertised `promptCapabilities.image`, otherwise a `ResourceLink` to a
   path the agent can read. Workspace mentions and uploaded non-image files are `ResourceLink`s.
   We never invent a parallel attachment protocol.
2. **Verbatim relay only.** Transcript rows are still raw ACP `session/update` JSON. The daemon
   emits its own `user_message_chunk` rows through the same `AcpUpdate` pipeline; it never
   re-models ACP payloads in protobuf.
3. **Immutable payload store.** Uploaded bytes live under `<data_dir>/attachments/` and are never
   modified or deleted during normal operation. SQLite holds metadata only. A partial upload is
   never visible: bytes are written to a temp sibling and atomically renamed.
4. **Layering.** `soramux-core` owns ids, sanitization, MIME sniffing, and the `AttachmentStore`
   trait. `soramux-storage` implements persistence. `soramux-runtime` owns ACP block construction
   and the confined workspace walk. `soramux-daemon` owns the filesystem store, RPCs, and actor
   wiring. `cargo xtask ledger` enforces this.
5. **Security.** Uploads are capped at 16 MiB and rejected with `INVALID_ARGUMENT` when empty or
   oversized. Stored paths are validated component-by-component and re-canonicalized on read, so
   a tampered SQLite row cannot escape `<data_dir>/attachments/`. Workspace search never follows
   symlinks and never leaves the session/project root.
6. **Zero-port default preserved.** All of this rides on the existing local IPC listener (or the
   opt-in `--web` loopback bridge). No new TCP listener is introduced.

---

## 2. Protobuf Contract (`proto/soramux/v1/`)

All changes are strictly additive.

### 2.1 `session.proto`

```proto
service SessionService {
  // …
  rpc UploadAttachment(UploadAttachmentRequest) returns (Attachment);
  rpc GetAttachment(GetAttachmentRequest) returns (GetAttachmentResponse);
}

message Attachment {
  string attachment_id = 1;   // "att_<uuidv7>"
  string name = 2;            // sanitized basename
  string mime_type = 3;       // sniffed (magic bytes win over the declared type)
  uint64 size_bytes = 4;
  int64 created_unix_ms = 5;
  bool is_image = 6;
}

message UploadAttachmentRequest {
  string name = 1;
  string mime_type = 2;
  bytes data = 3;
}

message GetAttachmentRequest { string attachment_id = 1; }
message GetAttachmentResponse {
  Attachment attachment = 1;
  bytes data = 2;
}

message CreateSessionRequest {
  // …
  // Field 18 stays reserved for `RuntimeMode runtime_mode` (T3 Code UX spec §7).
  repeated string initial_attachment_ids = 20;
  repeated string initial_resource_paths = 21;
}

message SendPromptRequest {
  // …
  repeated string attachment_ids = 5;
}
```

Field numbers 20/21 deliberately skip the `runtime_mode = 18` reservation from
[t3code-ux-and-orchestration.md §7](./t3code-ux-and-orchestration.md#7-additive-protobuf-contract-summary-protosoramuxv1)
so the two specs can land independently without a wire conflict.

### 2.2 `workspace.proto`

```proto
service WorkspaceService {
  // …
  rpc SearchWorkspaceFiles(SearchWorkspaceFilesRequest) returns (SearchWorkspaceFilesResponse);
}

message SearchWorkspaceFilesRequest {
  string session_id = 1; // takes precedence when set
  string project_id = 2; // searched at repo_root
  string query = 3;
  uint32 limit = 4;      // 0 = daemon default (50), capped at 200
}

message WorkspaceFileMatch {
  string relative_path = 1;
  string name = 2;
  uint64 size_bytes = 3;
}

message SearchWorkspaceFilesResponse {
  repeated WorkspaceFileMatch files = 1;
  bool truncated = 2;
}
```

Regenerate with `pnpm proto:lint && pnpm proto:gen`; the Rust (`crates/soramux-proto/src/generated/`)
and TS (`packages/proto-ts/src/gen/`) outputs are committed together with the `.proto` change.

---

## 3. Core Domain (`crates/soramux-core`)

`src/attachment.rs` is pure: no I/O, no async, no network.

- `new_attachment_id()` → `att_<uuidv7>`; `is_valid_attachment_id()` accepts only UUIDv7 bodies.
- `AttachmentRecord` (metadata: id, name, sniffed MIME, size, SHA-256, storage-relative path,
  `is_image`, timestamp) with `to_proto()`.
- `sanitize_attachment_name()` strips directory components (`/`, `\`), control characters, leading
  dots/whitespace, and truncates to 180 bytes while preserving the extension.
- `sniff_attachment_mime()` prefers magic bytes (PNG, JPEG, GIF, WebP, AVIF, PDF, ZIP, gzip, BMP,
  TIFF, SVG/XML, HTML), then a safe declared type, then the extension. Magic bytes always win so
  a mislabeled binary is not rendered as an image.
- `is_image_mime_type()` classifies previewable images (`image/png`, `image/jpeg`, `image/webp`,
  `image/gif`, `image/avif`, `image/svg+xml`, `image/bmp`, `image/tiff`).
- `MAX_ATTACHMENT_BYTES = 16 MiB`.

`src/storage.rs` adds the `AttachmentStore` trait:

```rust
async fn insert_attachment(&self, record: &AttachmentRecord) -> StorageResult<()>;
async fn get_attachment(&self, attachment_id: &str) -> StorageResult<Option<AttachmentRecord>>;
async fn get_attachments(&self, ids: &[String]) -> StorageResult<Vec<AttachmentRecord>>;
```

`src/auth.rs` adds `/soramux.v1.WorkspaceService/SearchWorkspaceFiles` to
`AGENT_ALLOWED_PROCEDURES`, keeping the agent token scoped to its own session/project.

---

## 4. Storage (`crates/soramux-storage`)

Migration `migrations/0005_attachments.sql`:

```sql
CREATE TABLE IF NOT EXISTS attachments (
  attachment_id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  mime_type TEXT NOT NULL,
  size_bytes INTEGER NOT NULL,
  sha256 TEXT NOT NULL,
  storage_rel_path TEXT NOT NULL,
  is_image INTEGER NOT NULL,
  created_unix_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_attachments_created_unix_ms
  ON attachments (created_unix_ms);
```

`SqliteStore` implements `AttachmentStore`. `get_attachments` preserves the requested order
(used when pairing resolved records with container staging paths) and a missing id simply yields
fewer rows; the daemon turns that into `NOT_FOUND`.

---

## 5. Runtime (`crates/soramux-runtime`)

### 5.1 Capability capture (`acp/mod.rs`)

`AcpInitInfo` now records `prompt_image_supported`, `prompt_audio_supported`, and
`prompt_embedded_context_supported` from `initialize.agentCapabilities.promptCapabilities`.
`soramux-daemon` serializes them into `Session.acpInitJson` as:

```json
"promptCapabilities": { "image": true, "audio": false, "embeddedContext": true }
```

### 5.2 `ResolvedAttachment`

```rust
pub struct ResolvedAttachment {
    pub attachment_id: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub is_image: bool,
    pub host_path: PathBuf,   // <data_dir>/attachments/<rel>
    pub agent_path: PathBuf,  // host path, or the container/WSL-visible path
}
```

### 5.3 `prompt_with_attachments`

`AcpSessionHandle::prompt()` delegates with `&[]`; `prompt_with_attachments()` keeps
`content_json` as a verbatim override. Otherwise it builds:

1. **Text** — when `request.text` is non-empty _or_ attachments exist, a `ContentBlock::Text`
   whose payload is the user's text plus (when attachments exist) a versioned metadata block so
   _any_ agent can resolve inline tokens it did not itself parse:

   ```text
   <soramux_context version="1">
   <context kind="image" id="att_…" name="image.png" mimeType="image/png" sizeBytes="65" attachmentId="att_…" path="file:///…"/>
   …
   </soramux_context>
   [Attached image "image.png" is saved at: /…/image.png]
   [Attached file "spec.pdf" is saved at: /…/spec.pdf]
   ```

2. **Workspace resource paths** — one confined `ContentBlock::ResourceLink` per
   `request.resource_paths` entry, mapped into `agent_root` when the agent is sandboxed.
3. **Attachments** — for each `ResolvedAttachment`:
   - image **and** `prompt_image_supported`: read `host_path`, base64-encode, push
     `ContentBlock::Image(ImageContent::new(data, mime).uri(file_uri(agent_path)))`;
   - otherwise: `ContentBlock::ResourceLink(name, file_uri(agent_path))` with MIME type and size.

The original user text is never rewritten in place; the enrichment is appended, so inline
`[Image: …; ref=att_…]` tokens survive verbatim for agents that prefer to parse them.

### 5.4 Confined workspace search (`workspace.rs`)

`search_workspace_files(root, query, limit)` walks a canonicalized root without following
symlinks, skipping `.git`, `.worktree`, `.soramux-attachments`, `node_modules`, `target`,
`dist`, `.next`, and `.turbo`. It bounds the walk at 10,000 entries, ranks exact basename
matches first, then basename prefix, basename substring, and finally path substring, and
truncates at `limit` (default 50, max 200).

---

## 6. Daemon (`crates/soramux-daemon`)

### 6.1 Body limits

Axum (`DefaultBodyLimit`) and connect-rust's own `Limits` are both raised to 24 MiB so a 16 MiB
upload plus protobuf framing reaches the handler instead of failing at the codec.

### 6.2 Attachment store (`attachment_store.rs`)

- `write_upload()` caps size before touching disk, sanitizes the name, sniffs the MIME, writes
  `.<id>.upload`, then renames to `<id>.<ext>`.
- `read_payload()` validates the storage-relative path (only `Component::Normal`), canonicalizes
  both root and candidate, and rejects any candidate that escapes the root.
- `sha256_hex()` records the content digest for audit/dedupe later.

### 6.3 `UploadAttachment` / `GetAttachment`

Operator-only (agent tokens are not on the allowlist). Empty or > 16 MiB payloads →
`INVALID_ARGUMENT`; malformed ids → `INVALID_ARGUMENT`; unknown ids → `NOT_FOUND`. Responses
carry the full payload, so the Web UI caches them as object URLs.

### 6.4 `SearchWorkspaceFiles`

Resolves `session_id` → `session.working_dir` (scoped to the caller) or `project_id` →
`project.repo_root`. Agent callers are pinned to their own session even when they omit
`session_id`; foreign sessions/projects return `PERMISSION_DENIED`.

### 6.5 `SessionActor` prompt flow

1. `CreateSessionRequest.initial_attachment_ids` / `initial_resource_paths` are carried into the
   state and dispatched as the initial prompt (attachments-only prompts are valid).
2. `send_prompt` accepts a prompt when **any** of `text`, `attachment_ids`, `resource_paths`, or
   `content_json` is non-empty. Attachment ids are resolved from SQLite; a missing id fails the
   whole prompt with `NOT_FOUND` before the turn starts. PTY sessions still reject attachments.
3. **Container staging.** When `agent_root.is_some()` (OCI / Apple Container / WSL), each payload
   is copied to `<working_dir>/.soramux-attachments/<storage_rel_path>` and `agent_path` is set to
   `<agent_root>/.soramux-attachments/<storage_rel_path>`. For git repos,
   `/.soramux-attachments/` is appended to `<repo_root>/.git/info/exclude` (best effort, no
   `.git` directory is ever created).
4. **User transcript rows.** Before dispatching to the ACP pump, the actor emits verbatim ACP
   `user_message_chunk` notifications sharing one `messageId` (`usr_<uuidv7>`):
   - `Text(request.text)` when non-empty,
   - `ResourceLink(uri = "soramux-attachment://<id>", name, mimeType, size)` per attachment,
   - `ResourceLink(uri = "soramux-workspace://<relative_path>", name)` per resource path.
5. **Index reservation.** `AcpSessionHandle::reserve_transcript_indices(n)` allocates `n` slots
   from the _same_ atomic counter the ACP client uses for agent notifications. The daemon
   persists/publishes the user rows first, then dispatches the prompt, so agent updates can never
   collide with or precede the user rows. Indices stay strictly monotonic across restarts
   (`first_index` resumes the persisted transcript).
6. The ACP pump calls `prompt_with_attachments(&request, &resolved)`.

---

## 7. SDK (`crates/soramux-sdk`)

`SoramuxClient` adds `upload_attachment`, `get_attachment`, and `search_workspace_files` via the
existing `unary_rpc!` macro, so CLI/MCP consumers get the same typed surface.

---

## 8. Web UI (`packages/web-ui`)

### 8.1 API layer (only place that talks to the daemon)

- `src/api/attachments.ts` — `useUploadAttachment()`, `useAttachment(id)`,
  `useAttachmentObjectUrl(id)` (Connect-Query with `staleTime/gcTime: Infinity` plus a small LRU
  of cached object URLs), and `clearAttachmentObjectUrls()`.
- `src/api/workspace.ts` — `useSearchWorkspaceFiles({ sessionId, projectId, query, enabled })`.

Components never call `fetch`/`WebSocket` directly; they use these hooks.

### 8.2 Composer (`src/features/composer/`)

- **`attachment-ref.ts`** — formats/parses the canonical tokens
  `[Image: <name>; ref=<id>]`, `[File: <name>; ref=<id>]`, and `@<relative_path>`;
  `formatFileSize()` renders `512 B` / `65 KB` / `1.2 MB`.
- **`prompt-editor.tsx`** — a `contentEditable` editor with atomic
  `contentEditable="false"` pills (16×16 thumbnail for images, file icon + size for files,
  `@` glyph + path for workspace files). It is IME-safe (`compositionstart`/`compositionend`,
  `keyCode === 229`), submits on `Enter` without Shift, lets `Backspace` delete whole pills,
  intercepts clipboard files (upload + pill at caret; plain text pastes as text), handles drag &
  drop with a drop-zone highlight, and opens an anchored `@` popover listing ready draft
  attachments _and_ workspace search results with Arrow/Enter/Escape navigation.
- **`composer-attachment-tray.tsx`** — thumbnail/file cards above the editor with an uploading
  spinner, error badge, click-to-preview, "insert ref", and `×` (removes the attachment and all
  of its inline pills).
- **`attachment-preview-dialog.tsx`** — Radix Dialog lightbox: images via the cached object URL,
  other files show metadata + download; workspace refs open in metadata-only mode and never call
  `GetAttachment`.
- **`use-composer-attachments.ts`** — owns draft state, revokes local preview URLs on unmount
  only, and derives the submitted id set as _inline tokens ∪ ready tray attachments_ so a tray
  attachment is always sent even if its pill was deleted.

Wired into both `MainHome` (`routes/(main)/_main/_modules/main-home.tsx`) and
`AcpTranscriptPanel`. The `+` button drives `<input type="file" multiple />`; submission is
disabled while any upload is in flight.

### 8.3 Transcript rendering (`src/features/transcript/`)

- `fold.ts` collects `soramux-attachment://` and `soramux-workspace://` `resource_link` blocks
  onto `MessageTranscriptItem.attachments` (coalescing by `messageId`) without polluting
  `item.text`.
- `transcript-attachments.tsx` renders the right-aligned preview strip above the user bubble and
  parses the bubble text with `parsePromptSegments`, turning tokens into clickable
  `[thumb] name size` pills wired to `AttachmentPreviewDialog`.

### 8.4 i18n

Every user-visible string lives in `messages/en.json` and `messages/zh.json` (Paraglide). No
"coming soon" attachment placeholder remains.

---

## 9. Testing

- **Core:** id shape, filename sanitization (traversal, control chars, long names), MIME magic
  sniffing vs declared type, image classification, extension derivation, `to_proto`.
- **Storage:** insert/get/get_attachments ordering and the `created_unix_ms` index.
- **Daemon E2E (`tests/daemon_e2e.rs`):** empty/oversized rejection, PNG sniffing with a lying
  declared type, path-traversal upload name, `GetAttachment` round-trip, malformed/unknown ids,
  project-scoped and session-scoped search (skipping `node_modules`/`.git`), and agent-token
  scoping.
- **ACP E2E (`tests/acp_daemon_e2e.rs`):** a mock agent advertises `promptCapabilities.image`;
  the test asserts the enriched `<soramux_context>` text, exactly one inlined image block, two
  resource links (document + workspace path), one shared `usr_…` messageId across the daemon's
  user chunks, strictly monotonic transcript indices, `.soramux-attachments` git exclusion,
  attachment-only prompts, and `NOT_FOUND` for missing ids.
- **Web UI:** `attachment-ref.test.ts` (format/parse/remove/size), `fold.test.ts` (attachment
  collection), and composer-state payload tests.

---

## 10. Out of Scope (Follow-ups)

- Attachment garbage collection / retention policy (payloads are currently immutable and never
  deleted automatically).
- Content-addressed dedupe across uploads (SHA-256 is recorded but not yet used as a key).
- Inline `audio` prompt blocks (capability is captured; the composer does not upload audio yet).
- Remote peer attachment proxying (the store is local to the daemon that owns the session).
