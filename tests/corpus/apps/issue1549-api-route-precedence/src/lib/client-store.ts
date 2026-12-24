"use client";

/**
 * Client-side store for the ToDo page.
 *
 * Holds the draft input value, the selected filter, the todo list, a
 * loading status and an error message. Every mutation checks
 * Response.ok before accepting it, parses the {error, details?} payload
 * on failure into visible error state, and reloads the committed list
 * from the API afterwards. resetAll calls the reset endpoint and reloads
 * the committed result.
 *
 * Also exports buildAnvilStateSnapshot(state), a JSON-serializable
 * observability snapshot that includes the live draft value and the
 * current filter selection so it changes on every keystroke or filter
 * change.
 *
 * The server persistence layer (src/lib/store.ts) is node-only; this
 * module is the browser-facing counterpart and talks exclusively to the
 * /api/todos routes.
 */

import { useCallback, useEffect, useState } from "react";

import type {
  AnvilStateSnapshot,
  ApiErrorResponse,
  ApiItemResponse,
  ApiListResponse,
  Todo,
  TodoFilter,
  TodoStatus,
} from "./types";

/** Extract a display message from an ApiErrorResponse payload. */
function describeError(body: ApiErrorResponse | null): string {
  if (body && typeof body.error === "string") {
    return body.details ? `${body.error} (${body.details})` : body.error;
  }
  return "Unknown error";
}

/** Internal state shape consumed by buildAnvilStateSnapshot. */
export interface TodoStoreState {
  draftValue: string;
  filter: TodoFilter;
  items: Todo[];
  status: TodoStatus;
  error: string | null;
}

/**
 * Build the JSON-serializable observability snapshot for the current
 * render. Includes the draft value and the current filter so the
 * snapshot changes immediately on keystroke or selection change.
 */
export function buildAnvilStateSnapshot(
  state: TodoStoreState,
): AnvilStateSnapshot {
  const { draftValue, filter, items, status, error } = state;
  const completedCount = items.filter((item) => item.completed).length;
  return {
    draftValue,
    filter,
    totalCount: items.length,
    activeCount: items.length - completedCount,
    completedCount,
    titles: items.map((item) => item.title),
    status,
    error,
  };
}

/** Client store hook used by the ToDo page. */
export function useTodoStore() {
  const [draftValue, setDraftValue] = useState("");
  const [filter, setFilter] = useState<TodoFilter>("all");
  const [items, setItems] = useState<Todo[]>([]);
  const [status, setStatus] = useState<TodoStatus>("idle");
  const [error, setError] = useState<string | null>(null);

  /** Reload the committed list from GET /api/todos (reads items). */
  const reload = useCallback(async (): Promise<string | null> => {
    setStatus("loading");
    try {
      const response = await fetch("/api/todos", { cache: "no-store" });
      const body: unknown = await response.json().catch(() => null);
      if (!response.ok) {
        setStatus("error");
        return describeError((body as ApiErrorResponse | null) ?? null);
      }
      const list = body as ApiListResponse | null;
      if (!list || !Array.isArray(list.items)) {
        setStatus("error");
        return "Unexpected response shape from /api/todos";
      }
      setItems(list.items);
      setStatus("ready");
      return null;
    } catch (cause) {
      setStatus("error");
      return cause instanceof Error ? cause.message : "Network error";
    }
  }, []);

  // Load committed state on mount.
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const message = await reload();
      if (!cancelled) setError(message);
    })();
    return () => {
      cancelled = true;
    };
  }, [reload]);

  /** Create a todo, then reload the committed result. */
  const addTodo = useCallback(async (): Promise<void> => {
    const title = draftValue.trim();
    if (title.length === 0) {
      setError("タスク名を入力してください");
      return;
    }
    setError(null);
    try {
      const response = await fetch("/api/todos", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ title }),
      });
      const body: unknown = await response.json().catch(() => null);
      if (!response.ok) {
        setError(describeError((body as ApiErrorResponse | null) ?? null));
        return;
      }
      const mutation = body as ApiItemResponse | null;
      if (!mutation || !mutation.item) {
        setError("Unexpected response shape when adding a task");
        return;
      }
      setDraftValue("");
      const message = await reload();
      setError(message);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Network error");
    }
  }, [draftValue, reload]);

  /** Toggle the completed flag of a todo via PATCH, then reload. */
  const toggleTodo = useCallback(
    async (id: string): Promise<void> => {
      setError(null);
      const target = items.find((item) => item.id === id);
      if (!target) return;
      try {
        const response = await fetch(`/api/todos/${encodeURIComponent(id)}`, {
          method: "PATCH",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ completed: !target.completed }),
        });
        const body: unknown = await response.json().catch(() => null);
        if (!response.ok) {
          setError(describeError((body as ApiErrorResponse | null) ?? null));
          return;
        }
        const message = await reload();
        setError(message);
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : "Network error");
      }
    },
    [items, reload],
  );

  /** Remove a todo via DELETE, then reload. */
  const removeTodo = useCallback(
    async (id: string): Promise<void> => {
      setError(null);
      try {
        const response = await fetch(`/api/todos/${encodeURIComponent(id)}`, {
          method: "DELETE",
        });
        const body: unknown = await response.json().catch(() => null);
        if (!response.ok) {
          setError(describeError((body as ApiErrorResponse | null) ?? null));
          return;
        }
        const message = await reload();
        setError(message);
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : "Network error");
      }
    },
    [reload],
  );

  /** Reset the collection through the reset endpoint, then reload. */
  const resetAll = useCallback(async (): Promise<void> => {
    setError(null);
    try {
      const response = await fetch("/api/todos/reset", { method: "POST" });
      const body: unknown = await response.json().catch(() => null);
      if (!response.ok) {
        setError(describeError((body as ApiErrorResponse | null) ?? null));
        return;
      }
      setDraftValue("");
      const message = await reload();
      setError(message);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Network error");
    }
  }, [reload]);

  return {
    draftValue,
    filter,
    items,
    status,
    error,
    addTodo,
    toggleTodo,
    removeTodo,
    resetAll,
    setDraftValue,
    setFilter,
  };
}