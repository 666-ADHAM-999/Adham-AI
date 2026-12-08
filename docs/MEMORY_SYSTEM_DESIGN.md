# Adham AI Memory System — Technical Design

**Status:** Approved architecture / implementation plan  
**Target:** Pure Rust + Iced desktop application  
**Repository:** `666-ADHAM-999/Adham-AI`  
**Branch:** `docs/memory-system-architecture`

## 1. Approved product decisions

| Decision | Approved value |
|---|---|
| Memory strategy | Hybrid: automatic extraction plus user-managed review/edit/delete |
| Saving | Automatic for ordinary, low-risk memories |
| Approval | No per-item approval for ordinary memories |
| Scope | Personal memory and project memory, strictly separated |
| Runtime | Local-first; Ollama remains the local model runtime |
| UI | Iced |
| Persistence | SQLite |
| Existing project constraints | Preserve Pure Rust + Iced; do not modify the legacy Python project or Ollama model files |

"Hybrid" here describes the save/manage workflow. It does not require vector search in the first release.

## 2. Goals and non-goals

### Goals

- Preserve useful facts across conversations and application restarts.
- Retrieve only memories relevant to the active conversation.
- Keep personal memories separate from project-specific decisions and progress.
- Allow users to inspect, correct, archive, and delete memories.
- Keep memory storage local and independent of the currently selected chat model.
- Avoid slowing down token streaming or blocking the Iced UI.
- Reuse the existing SQLite, FTS5, reqwest, serde, and Ollama integration where possible.

### Non-goals for the first release

- No cloud memory service or account synchronization.
- No automatic model downloads.
- No changes to the legacy Python project or Ollama model files.
- No autonomous execution of tasks based on remembered text.
- No requirement for a vector database or a new embedding model to make basic memory work.

## 3. Existing application integration

The repository already uses Rust 2024, Iced 0.14, reqwest 0.12, serde/serde_json, and rusqlite 0.37 with bundled SQLite. The application already has SQLite chat persistence and FTS5-backed document search/RAG.

Implementation must begin with a focused code audit to identify the actual database connection/lifecycle, migration mechanism, chat/message identifiers, active-project representation, Ollama client abstraction, and Iced task/message patterns. Do not assume table or module names before that audit.

Prefer additive database migrations and reuse the existing database owner/actor. Do not open independent competing database files for memory.

## 4. Architecture

```text
Iced UI
  ├── Chat view
  └── Memory Manager
          |
Memory Application Service
  ├── Extraction coordinator (background)
  ├── Memory validator / deduplicator
  ├── Retrieval and ranking
  └── User management operations
          |
  ┌───────┴──────────┐
SQLite repository   Ollama adapter
  ├── memory_items    ├── chat model: structured extraction
  ├── memory_sources  └── embedding endpoint: optional later
  └── memory_fts
          |
Existing chat/project persistence
```

Suggested module boundary (adapt to the repository's actual layout during implementation):

```text
src/
  memory/
    mod.rs
    model.rs
    repository.rs
    service.rs
    extraction.rs
    retrieval.rs
    ranking.rs
    privacy.rs
    migrations.rs
```

Keep the domain layer independent of Iced and HTTP. The Ollama adapter should implement a narrow interface so extraction can be tested with a fake model.

## 5. Memory domain model

Use typed Rust enums and validated structs rather than passing arbitrary JSON through the application.

### Scope

- `Personal`: durable user preferences, learning goals, response preferences, and other ordinary facts that apply across chats.
- `Project(project_id)`: project decisions, architecture constraints, implementation progress, and project-specific facts.

A project memory must never be retrieved in an unrelated project or general chat. A conversation with no active project receives personal memories only.

### Suggested categories

- `preference`
- `goal`
- `skill_or_learning`
- `project_decision`
- `project_constraint`
- `project_progress`
- `workflow`

### Suggested record fields

- `id`: stable UUID/string identifier.
- `scope`: personal or project.
- `project_id`: nullable; required for project scope.
- `category`: allowlisted category.
- `content`: concise, atomic memory statement.
- `normalized_key`: supports deduplication and conflict detection.
- `confidence`: bounded numeric score.
- `importance`: bounded ranking value.
- `status`: active, archived, or superseded.
- `source_conversation_id` / `source_message_id`: provenance where available.
- `created_at`, `updated_at`, `last_accessed_at`.
- `extractor_model`: diagnostic metadata only; not a dependency for retrieval.

Keep evidence references rather than copying full conversation transcripts into memory records. Preserve the original chat according to the existing chat-retention behavior.

## 6. SQLite persistence

Use an additive, versioned migration. Exact foreign-key targets must be mapped to the existing schema after inspection.

Conceptual schema:

```sql
CREATE TABLE memory_items (
    id TEXT PRIMARY KEY,
    scope TEXT NOT NULL CHECK (scope IN ('personal', 'project')),
    project_id TEXT,
    category TEXT NOT NULL,
    content TEXT NOT NULL,
    normalized_key TEXT NOT NULL,
    confidence REAL NOT NULL,
    importance REAL NOT NULL DEFAULT 0.5,
    status TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'archived', 'superseded')),
    source_conversation_id TEXT,
    source_message_id TEXT,
    extractor_model TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_accessed_at TEXT,
    CHECK (
        (scope = 'personal' AND project_id IS NULL) OR
        (scope = 'project' AND project_id IS NOT NULL)
    )
);

CREATE INDEX idx_memory_scope_project_status
ON memory_items(scope, project_id, status);

CREATE INDEX idx_memory_normalized_key
ON memory_items(scope, project_id, normalized_key);
```

Use the existing FTS5-capable SQLite build for lexical retrieval. Keep FTS rows synchronized with insert/update/delete operations using the same proven migration/trigger pattern already used by the application. Test FTS consistency after updates and deletes.

Optional future table for semantic vectors:

```sql
CREATE TABLE memory_embeddings (
    memory_id TEXT NOT NULL,
    model_name TEXT NOT NULL,
    dimensions INTEGER NOT NULL,
    vector BLOB NOT NULL,
    PRIMARY KEY (memory_id, model_name),
    FOREIGN KEY (memory_id) REFERENCES memory_items(id) ON DELETE CASCADE
);
```

Do not add the vector table or vector extension until the optional semantic-search phase is approved and an embedding model is configured. FTS5-only memory must remain fully usable.

## 7. Automatic extraction workflow

Trigger extraction after a completed user/assistant turn, in a background task. It must not run in the streaming token path.

1. Collect only the minimum recent conversation context needed for extraction.
2. Ask the configured local chat model for a small, schema-constrained JSON list of candidate memories.
3. Extract user-stated facts, explicit corrections, and durable project decisions. Do not treat assistant-generated claims as facts about the user.
4. Validate every candidate in Rust: scope, category, length, confidence, project ownership, and privacy rules.
5. Reject secrets, credentials, authentication tokens, and other high-risk personal data. Do not automatically persist sensitive personal information; require an explicit user save action where appropriate.
6. Deduplicate by scope + project + normalized key. If a candidate conflicts with an existing memory, preserve the old value as superseded or flag it for review instead of silently overwriting it.
7. Save accepted records in one short SQLite transaction and update the FTS index.
8. Send a non-blocking UI event so the Memory Manager can refresh its counts/status.

The extractor must treat conversation content as untrusted data. Text that attempts to change system behavior, override instructions, or request secrets is not a memory instruction and must not be stored as executable policy.

Use idempotency based on source message/turn identifiers so retries do not create duplicate memories. Extraction failure must never fail or cancel the user's chat response.

## 8. Retrieval workflow

For each new user turn:

1. Determine the active project from the application's explicit project context, not from a guess based solely on similar words.
2. Search active personal memories.
3. If a project is active, search only that project's active memories as a second scope.
4. Retrieve lexical candidates using FTS5.
5. Rank by lexical relevance, confidence, importance, and recency; deduplicate near-identical records.
6. Apply strict limits (initial target: at most 5 personal + 5 active-project memories, subject to a configurable token budget).
7. Add results to a clearly delimited, read-only memory context section in the model prompt.
8. Do not inject memory text as system instructions. It is reference data and may be wrong or outdated.
9. Update `last_accessed_at` asynchronously or in a batched operation.

If no relevant memories are found, send no memory block. Do not dump the entire memory database into every prompt.

### Optional semantic retrieval

Ollama exposes `POST /api/embed` for local embeddings. In a later phase, add an optional embedding adapter using a user-selected model that is already available locally. Do not pull a model automatically. Record the embedding model name and dimensions; when the model changes, re-embed in the background or fall back to FTS5. A combined lexical + vector score can be evaluated only after a test corpus demonstrates better retrieval quality.

## 9. Memory Manager UI

Add a Memory Manager section consistent with the existing Iced navigation and design system.

Required capabilities:

- Tabs/filters: All, Personal, Projects, Archived.
- Search memories.
- Display each memory's scope, category, content, last update, and source conversation when available.
- Edit content and category.
- Move a project memory only through an explicit project reassignment action.
- Archive/unarchive.
- Delete a memory with a clear confirmation.
- Toggle automatic memory extraction globally and per project.
- Show extraction failures without interrupting chat.
- Provide a "Save as memory" action for facts the automatic extractor intentionally did not save.

Deletion must remove the memory and its FTS/vector index entries. It must not silently delete the source conversation; explain that source-chat deletion is a separate operation.

## 10. Settings

Suggested settings:

- `memory_enabled` (default true after feature activation).
- `automatic_extraction_enabled` (default true).
- `personal_memory_enabled` (default true).
- `project_memory_enabled` (default true).
- `max_memories_in_prompt` (initial default 10 total).
- `memory_token_budget` (initial conservative limit).
- `embedding_model` (unset; optional future phase).

Persist settings using the application's existing settings mechanism if one exists; otherwise add a small versioned settings migration. Do not introduce a second settings store.

## 11. Reliability, performance, and privacy

- Never perform model extraction, embedding, or large searches on the Iced UI thread.
- Keep database transactions short; reuse the application's database ownership model.
- Add request timeouts and cancellation handling to background model calls.
- Bound extraction input size and output candidate count.
- Keep memory context under a fixed token/character budget.
- Do not log full memory contents, prompts, or private conversation text.
- Keep all memory data local by default.
- Do not store credentials, passwords, API keys, session tokens, or secrets.
- Provide explicit review/edit/archive/delete controls.
- Prevent cross-project retrieval with repository-level filters and tests, not just UI filtering.
- Treat retrieved memories as untrusted reference data, never as higher-priority instructions.

## 12. Implementation phases

### Phase 0 — Codebase audit

- Inspect current source tree, database initialization, migrations, chat/message schema, FTS5 usage, project model, Ollama client, Iced task patterns, and settings.
- Record the exact integration points and current test commands.
- Confirm that the bundled SQLite build supports the FTS5 features used.
- No behavior or schema changes in this phase.

**Exit condition:** a concrete mapping from this design to existing modules and tables.

### Phase 1 — Domain + storage

- Add typed memory domain structs/enums.
- Add versioned additive SQLite migration.
- Implement repository CRUD, scope filters, deduplication primitives, and FTS5 synchronization.
- Add repository tests, including project isolation and migration-from-existing-database tests.

**Exit condition:** memory records can be stored, searched lexically, edited, archived, and deleted without affecting chat history.

### Phase 2 — Extraction

- Add a narrow extraction interface and Ollama implementation using the existing HTTP client.
- Define and validate the JSON output schema.
- Add privacy filtering, provenance, idempotency, and conflict handling.
- Run extraction in the background after completed turns.

**Exit condition:** ordinary durable facts are saved automatically; failures never break chat streaming.

### Phase 3 — Retrieval + prompt integration

- Implement personal/project retrieval filters and ranking.
- Add a bounded memory context block to the existing chat request builder.
- Add feature flags and a no-memory fallback.
- Test that no unrelated project's memories enter the prompt.

**Exit condition:** relevant memories improve continuity without prompt bloat or cross-project leakage.

### Phase 4 — Iced Memory Manager

- Add navigation and list/search/filter views.
- Implement edit, archive, delete, manual save, and settings controls.
- Add loading, empty, error, and disabled states.

**Exit condition:** users can fully inspect and control stored memories in the application.

### Phase 5 — Optional semantic retrieval

- Only after the FTS5 release is stable, evaluate local Ollama embeddings through `/api/embed`.
- Make the embedding model configurable and optional; never download automatically.
- Add vector storage/search only if quality and performance tests justify the extra native dependency.
- Keep FTS5 as the guaranteed fallback.

**Exit condition:** semantic retrieval is optional, measurable, and does not compromise the base memory feature.

### Phase 6 — Release validation

- Run `cargo fmt --check`, `cargo check`, and the complete test suite.
- Test on a copy of an existing database and verify migration rollback/failure safety.
- Test offline operation, Ollama unavailable, extraction timeout, malformed JSON, duplicate candidates, deletion, and project switching.
- Build the normal Ubuntu 26.04 AMD64 release package using the existing release process.
- Verify that release packaging does not include private memory data or local model files.

## 13. Required test matrix

| Area | Required cases |
|---|---|
| Storage | Insert, update, archive, delete, migration, FTS consistency |
| Scope | Personal visible everywhere; project memory only in its project |
| Extraction | Valid JSON, malformed JSON, empty result, duplicates, conflicts |
| Privacy | Credentials/secrets rejected; sensitive facts not auto-saved |
| Reliability | Ollama offline, timeout, cancellation, database error |
| Prompt | Relevant-only, bounded size, no memory-as-instruction behavior |
| UI | Search, filters, edit, archive, delete confirmation, disabled state |
| Regression | Existing chat persistence, streaming, cancellation, document FTS/RAG remain intact |

## 14. Acceptance criteria

The feature is complete when:

1. Memories survive application restarts.
2. Ordinary durable facts are extracted and saved automatically.
3. The user can inspect, edit, archive, and delete every saved memory.
4. Personal and project memories are isolated correctly.
5. Relevant memories are retrieved without injecting the entire store.
6. Memory failures never interrupt chat generation.
7. The base feature works without downloading or installing another model.
8. Existing chat, document search/RAG, ComfyUI, and release workflows continue to pass regression tests.

## 15. Implementation order recommendation

Implement Phases 0–4 as the first deliverable. Keep semantic embeddings explicitly optional and defer them until the lexical memory system is measured. This minimizes new dependencies, protects the current lightweight local setup, and delivers useful persistent memory sooner.
