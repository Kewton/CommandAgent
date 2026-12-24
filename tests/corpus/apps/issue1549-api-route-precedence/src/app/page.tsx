"use client";

import { useCallback, useEffect, useMemo } from "react";

import {
  buildAnvilStateSnapshot,
  useTodoStore,
} from "@/lib/client-store";
import type { AnvilStateSnapshot, TodoFilter, TodoStatus } from "@/lib/types";

const FILTERS: Array<{ value: TodoFilter; label: string }> = [
  { value: "all", label: "すべて" },
  { value: "active", label: "未完了" },
  { value: "completed", label: "完了済み" },
];

const STATUS_LABELS: Record<TodoStatus, string> = {
  idle: "待機中",
  loading: "読み込み中...",
  ready: "準備完了",
  error: "エラー",
};

/**
 * Simple ToDo app: add tasks, toggle completion, delete, filter and reset.
 *
 * All state lives in useTodoStore (src/lib/store.ts); every mutation is
 * checked with Response.ok, failures from {error, details?} payloads are
 * surfaced as visible error state, and the committed list is reloaded
 * after every mutation.
 *
 * Observability hooks:
 * - root container exposes data-anvil-state (JSON via
 *   buildAnvilStateSnapshot, includes the live draft value and filter)
 * - text entry carries data-anvil-action="input"
 * - the add control carries data-anvil-action="primary"
 * - restart controls (visible in both active and empty/terminal states)
 *   and an Alt+R keyboard hook carry data-anvil-action="restart"
 */
export default function Page() {
  const {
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
  } = useTodoStore();

  const snapshot: AnvilStateSnapshot = useMemo(
    () => buildAnvilStateSnapshot({ draftValue, filter, items, status, error }),
    [draftValue, filter, items, status, error],
  );

  const visibleItems = useMemo(() => {
    if (filter === "active") return items.filter((item) => !item.completed);
    if (filter === "completed") return items.filter((item) => item.completed);
    return items;
  }, [items, filter]);

  const activeCount = items.filter((item) => !item.completed).length;
  const completedCount = items.length - activeCount;

  // Alt+R restart hook: reachable during active use, bound to resetAll.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.altKey && (event.key === "r" || event.key === "R")) {
        event.preventDefault();
        void resetAll();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [resetAll]);

  const handleSubmit = useCallback(
    (event: React.FormEvent<HTMLFormElement>) => {
      event.preventDefault();
      void addTodo();
    },
    [addTodo],
  );

  return (
    <main
      className="mx-auto flex min-h-screen max-w-2xl flex-col gap-6 px-4 py-10"
      data-anvil-state={JSON.stringify(snapshot)}
    >
      <header className="flex flex-col gap-3">
        <div className="flex items-center justify-between gap-3">
          <h1 className="text-3xl font-bold tracking-tight text-slate-900">
            タスク管理 ToDo
          </h1>
          {/* Restart control visible in the active state (todos present). */}
          {items.length > 0 ? (
            <button
              type="button"
              data-anvil-action="restart"
              onClick={() => void resetAll()}
              title="Alt+R でもリセットできます"
              className="rounded-lg border border-slate-300 px-4 py-2 text-sm font-semibold text-slate-700 transition hover:bg-slate-100"
            >
              リセット
            </button>
          ) : null}
        </div>
        <p className="text-sm text-slate-600">
          全 {items.length} 件 ・ 未完了 {activeCount} 件 ・ 完了{" "}
          {completedCount} 件 ・ {STATUS_LABELS[status]}
        </p>
      </header>

      <form
        onSubmit={handleSubmit}
        className="flex flex-col gap-3 sm:flex-row"
        aria-label="Add a task"
      >
        <input
          type="text"
          value={draftValue}
          onChange={(event) => setDraftValue(event.target.value)}
          placeholder="新しいタスクを入力..."
          aria-label="New task title"
          data-anvil-action="input"
          className="flex-1 rounded-lg border border-slate-300 bg-white px-4 py-2 text-slate-900 outline-none focus:border-blue-500 focus:ring-2 focus:ring-blue-200"
        />
        <button
          type="submit"
          data-anvil-action="primary"
          disabled={status === "loading"}
          className="rounded-lg bg-blue-600 px-5 py-2 font-semibold text-white transition hover:bg-blue-700 disabled:opacity-50"
        >
          タスクを追加
        </button>
      </form>

      {error ? (
        <p
          data-anvil-error
          role="alert"
          className="rounded-lg border border-red-300 bg-red-50 px-4 py-3 text-sm text-red-700"
        >
          {error}
        </p>
      ) : null}

      <nav
        aria-label="Filter tasks"
        className="flex flex-wrap gap-2"
        data-selected-filter={filter}
      >
        {FILTERS.map((option) => (
          <button
            key={option.value}
            type="button"
            data-filter={option.value}
            aria-pressed={filter === option.value}
            onClick={() => setFilter(option.value)}
            className={
              filter === option.value
                ? "rounded-full bg-blue-600 px-4 py-1.5 text-sm font-semibold text-white"
                : "rounded-full border border-slate-300 px-4 py-1.5 text-sm text-slate-700 transition hover:bg-slate-100"
            }
          >
            {option.label}
          </button>
        ))}
      </nav>

      <section aria-label="Task list" className="flex flex-col gap-2">
        {status === "loading" && items.length === 0 ? (
          <p className="text-sm text-slate-500">読み込み中...</p>
        ) : visibleItems.length === 0 ? (
          <p className="text-sm text-slate-500">
            {items.length === 0
              ? "タスクがありません。上の入力欄から追加できます。"
              : "このフィルタに一致するタスクはありません。"}
          </p>
        ) : (
          <ul className="flex flex-col gap-2">
            {visibleItems.map((item) => (
              <li
                key={item.id}
                className="flex items-center justify-between gap-3 rounded-lg border border-slate-200 bg-white px-4 py-3 shadow-sm"
              >
                <span
                  className={
                    item.completed
                      ? "text-slate-400 line-through"
                      : "text-slate-900"
                  }
                >
                  {item.title}
                </span>
                <span className="flex gap-2">
                  <button
                    type="button"
                    data-anvil-action="complete"
                    data-completed={item.completed ? "true" : "false"}
                    onClick={() => void toggleTodo(item.id)}
                    className={
                      item.completed
                        ? "rounded-md border border-slate-300 px-3 py-1.5 text-sm text-slate-600 transition hover:bg-slate-100"
                        : "rounded-md bg-emerald-600 px-3 py-1.5 text-sm font-semibold text-white transition hover:bg-emerald-700"
                    }
                  >
                    {item.completed ? "未完了に戻す" : "完了にする"}
                  </button>
                  <button
                    type="button"
                    data-anvil-action="delete"
                    onClick={() => void removeTodo(item.id)}
                    className="rounded-md border border-red-300 px-3 py-1.5 text-sm text-red-600 transition hover:bg-red-50"
                  >
                    削除
                  </button>
                </span>
              </li>
            ))}
          </ul>
        )}
      </section>

      <footer className="mt-auto flex justify-end">
        {/* Restart control also visible in the terminal/empty state. */}
        {items.length === 0 ? (
          <button
            type="button"
            data-anvil-action="restart"
            onClick={() => void resetAll()}
            title="Alt+R でもリセットできます"
            className="rounded-lg border border-slate-300 px-4 py-2 text-sm font-semibold text-slate-700 transition hover:bg-slate-100"
          >
            リセット（Alt+R）
          </button>
        ) : (
          <p className="text-xs text-slate-400">
            リセットは Alt+R でも実行できます
          </p>
        )}
      </footer>
    </main>
  );
}