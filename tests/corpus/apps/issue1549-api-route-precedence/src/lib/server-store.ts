/**
 * Server-side persistence layer for todos (node-only, imported by the
 * /api/todos route handlers — never by client components).
 *
 * - Data lives in `data/todos.json` (a JSON array of Todo objects).
 * - The file is initialized only when the read fails with ENOENT; a valid
 *   empty array counts as existing data, not as missing.
 * - Parse failures and other I/O errors surface as StorageError (mapped
 *   to 5xx by routes) and never overwrite existing data.
 * - All read-modify-write transactions are serialized through a single
 *   in-process promise chain.
 * - Commits write `data/todos.json.tmp` then atomically rename it onto
 *   `data/todos.json`.
 * - Only `node:fs/promises` and `node:crypto.randomUUID` are used.
 *
 * The client-facing store hook (useTodoStore / buildAnvilStateSnapshot)
 * lives in src/lib/store.ts.
 */

import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { randomUUID } from "node:crypto";

import type { Todo, TodoCreateInput, TodoPatchInput } from "./types";

const DATA_DIR = "data";
const DATA_FILE = "data/todos.json";
const TEMP_FILE = "data/todos.json.tmp";

/** Typed error for invalid inputs; routes map this to HTTP 400. */
export class ValidationError extends Error {
  readonly status = 400;
  readonly kind = "validation" as const;
  readonly details: string | undefined;

  constructor(message: string, details?: string) {
    super(message);
    this.name = "ValidationError";
    this.details = details;
  }
}

/** Typed error for missing records; routes map this to HTTP 404. */
export class NotFoundError extends Error {
  readonly status = 404;
  readonly kind = "not_found" as const;

  constructor(message: string) {
    super(message);
    this.name = "NotFoundError";
  }
}

/**
 * Typed error for storage/serialization problems; routes map this to
 * HTTP 500. Existing data is never overwritten when this is thrown.
 */
export class StorageError extends Error {
  readonly status = 500;
  readonly kind = "storage" as const;
  readonly details: string | undefined;

  constructor(message: string, details?: string) {
    super(message);
    this.name = "StorageError";
    this.details = details;
  }
}

/** Generate a fresh unique id for a todo. */
export function newId(): string {
  return randomUUID();
}

/* ------------------------------------------------------------------ */
/* Validation                                                          */
/* ------------------------------------------------------------------ */

function assertTitle(value: unknown): string {
  if (typeof value !== "string") {
    throw new ValidationError("Invalid todo", "title must be a string");
  }
  const trimmed = value.trim();
  if (trimmed.length === 0) {
    throw new ValidationError("Invalid todo", "title must not be empty");
  }
  return trimmed;
}

function assertCompleted(value: unknown): boolean {
  if (typeof value !== "boolean") {
    throw new ValidationError("Invalid patch", "completed must be a boolean");
  }
  return value;
}

function isValidTimestamp(value: unknown): boolean {
  if (typeof value !== "string") return false;
  const time = Date.parse(value);
  return Number.isFinite(time);
}

/** Validate a value read back from disk as a Todo record. */
function assertStoredTodo(value: unknown, index: number): Todo {
  if (typeof value !== "object" || value === null) {
    throw new StorageError(
      "Corrupt todo data",
      `entry at index ${index} is not an object`,
    );
  }
  const record = value as Record<string, unknown>;
  if (typeof record.id !== "string" || record.id.length === 0) {
    throw new StorageError(
      "Corrupt todo data",
      `entry at index ${index} has an invalid id`,
    );
  }
  if (typeof record.title !== "string" || record.title.trim().length === 0) {
    throw new StorageError(
      "Corrupt todo data",
      `entry at index ${index} has an invalid title`,
    );
  }
  if (typeof record.completed !== "boolean") {
    throw new StorageError(
      "Corrupt todo data",
      `entry at index ${index} has an invalid completed flag`,
    );
  }
  if (!isValidTimestamp(record.createdAt)) {
    throw new StorageError(
      "Corrupt todo data",
      `entry at index ${index} has an invalid createdAt`,
    );
  }
  if (
    record.completedAt !== null &&
    !isValidTimestamp(record.completedAt)
  ) {
    throw new StorageError(
      "Corrupt todo data",
      `entry at index ${index} has an invalid completedAt`,
    );
  }
  return {
    id: record.id,
    title: record.title,
    completed: record.completed,
    createdAt: record.createdAt as string,
    completedAt: record.completedAt as string | null,
  };
}

/** Validate the whole parsed JSON payload as a todo array. */
function assertStoredTodos(value: unknown): Todo[] {
  if (!Array.isArray(value)) {
    throw new StorageError(
      "Corrupt todo data",
      "data/todos.json must contain a JSON array",
    );
  }
  return value.map(assertStoredTodo);
}

/* ------------------------------------------------------------------ */
/* Serialization chain                                                 */
/* ------------------------------------------------------------------ */

let chain: Promise<unknown> = Promise.resolve();

/**
 * Serialize a read-modify-write transaction onto the shared promise chain
 * so transactions never interleave within this process.
 */
function serialize<T>(task: () => Promise<T>): Promise<T> {
  const run = chain.then(task, task);
  // Keep the chain alive regardless of whether this transaction fails.
  chain = run.then(
    () => undefined,
    () => undefined,
  );
  return run;
}

/* ------------------------------------------------------------------ */
/* Read / commit primitives                                            */
/* ------------------------------------------------------------------ */

function isNodeErrorWithCode(error: unknown): error is { code: string } {
  return (
    typeof error === "object" &&
    error !== null &&
    "code" in error &&
    typeof (error as { code: unknown }).code === "string"
  );
}

/** Internal sentinel: the data file does not exist yet. */
class MissingDataError extends Error {
  constructor() {
    super("data/todos.json is missing");
    this.name = "MissingDataError";
  }
}

/** Read and validate data/todos.json. Throws StorageError on corruption. */
async function readTodosFile(): Promise<Todo[]> {
  let raw: string;
  try {
    raw = await readFile(DATA_FILE, "utf8");
  } catch (error) {
    if (isNodeErrorWithCode(error) && error.code === "ENOENT") {
      // Missing file only: caller decides whether to initialize.
      throw new MissingDataError();
    }
    throw new StorageError(
      "Failed to read todo data",
      error instanceof Error ? error.message : String(error),
    );
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    throw new StorageError(
      "Failed to parse todo data",
      error instanceof Error ? error.message : String(error),
    );
  }

  return assertStoredTodos(parsed);
}

/** Atomically commit todos: write tmp, then rename onto the data file. */
async function commitTodosFile(todos: Todo[]): Promise<void> {
  try {
    await mkdir(DATA_DIR, { recursive: true });
    await writeFile(TEMP_FILE, JSON.stringify(todos, null, 2) + "\n", "utf8");
    await rename(TEMP_FILE, DATA_FILE);
  } catch (error) {
    throw new StorageError(
      "Failed to persist todo data",
      error instanceof Error ? error.message : String(error),
    );
  }
}

/* ------------------------------------------------------------------ */
/* Public API                                                          */
/* ------------------------------------------------------------------ */

/**
 * Load all todos. Initializes data/todos.json as an empty array only when
 * the file is missing (ENOENT). Corruption or other I/O errors throw
 * StorageError without overwriting existing data.
 */
export async function loadTodos(): Promise<Todo[]> {
  return serialize(async () => {
    try {
      return await readTodosFile();
    } catch (error) {
      if (error instanceof MissingDataError) {
        await commitTodosFile([]);
        return [] as Todo[];
      }
      throw error;
    }
  });
}

/**
 * Validate the create input, append a new todo, and commit atomically.
 * Returns the persisted item.
 */
export async function addTodo(input: TodoCreateInput): Promise<Todo> {
  const title = assertTitle(input?.title);
  const now = new Date().toISOString();

  return serialize(async () => {
    let todos: Todo[];
    try {
      todos = await readTodosFile();
    } catch (error) {
      if (error instanceof MissingDataError) {
        todos = [];
      } else {
        throw error;
      }
    }

    const item: Todo = {
      id: newId(),
      title,
      completed: false,
      createdAt: now,
      completedAt: null,
    };
    const next = [...todos, item];
    await commitTodosFile(next);
    return item;
  });
}

/**
 * Validate the patch input, flip the completed flag on the matching todo
 * (updating completedAt), and commit atomically. Throws NotFoundError when
 * no todo carries the given id.
 */
export async function setTodoCompleted(
  id: string,
  input: TodoPatchInput,
): Promise<Todo> {
  if (typeof id !== "string" || id.trim().length === 0) {
    throw new ValidationError("Invalid todo id", "id must be a non-empty string");
  }
  const completed = assertCompleted(input?.completed);
  const now = new Date().toISOString();

  return serialize(async () => {
    let todos: Todo[];
    try {
      todos = await readTodosFile();
    } catch (error) {
      if (error instanceof MissingDataError) {
        todos = [];
      } else {
        throw error;
      }
    }

    const index = todos.findIndex((todo) => todo.id === id);
    if (index === -1) {
      throw new NotFoundError(`No todo with id ${id}`);
    }

    const current = todos[index];
    const updated: Todo = {
      ...current,
      completed,
      completedAt: completed ? (current.completedAt ?? now) : null,
    };
    const next = todos.slice();
    next[index] = updated;
    await commitTodosFile(next);
    return updated;
  });
}

/**
 * Remove the todo with the given id and commit atomically. Returns the
 * removed item. Throws NotFoundError when no todo carries the given id.
 */
export async function deleteTodo(id: string): Promise<Todo> {
  if (typeof id !== "string" || id.trim().length === 0) {
    throw new ValidationError("Invalid todo id", "id must be a non-empty string");
  }

  return serialize(async () => {
    let todos: Todo[];
    try {
      todos = await readTodosFile();
    } catch (error) {
      if (error instanceof MissingDataError) {
        todos = [];
      } else {
        throw error;
      }
    }

    const index = todos.findIndex((todo) => todo.id === id);
    if (index === -1) {
      throw new NotFoundError(`No todo with id ${id}`);
    }

    const removed = todos[index];
    const next = todos.slice();
    next.splice(index, 1);
    await commitTodosFile(next);
    return removed;
  });
}

/** Reset the store to an empty list and commit atomically. */
export async function resetTodos(): Promise<Todo[]> {
  return serialize(async () => {
    await commitTodosFile([]);
    return [] as Todo[];
  });
}

/**
 * Classify an unknown thrown value into a route-friendly error shape.
 * Routes use this to build ApiErrorResponse bodies ({error, details?}).
 */
export function readErrorResponse(
  error: unknown,
): { status: number; body: { error: string; details?: string } } {
  if (
    error instanceof ValidationError ||
    error instanceof NotFoundError ||
    error instanceof StorageError
  ) {
    const body: { error: string; details?: string } = { error: error.message };
    if (error instanceof StorageError || error instanceof ValidationError) {
      if (error.details) body.details = error.details;
    }
    return { status: error.status, body };
  }
  return {
    status: 500,
    body: {
      error: "Internal server error",
      details: error instanceof Error ? error.message : String(error),
    },
  };
}