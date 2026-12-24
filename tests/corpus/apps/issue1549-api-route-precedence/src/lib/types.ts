/**
 * Shared domain and API types used by both the ToDo page and the route
 * modules. The page and the API exchange exactly the response contracts
 * declared here.
 */

/** A single persisted todo item. */
export interface Todo {
  id: string;
  title: string;
  completed: boolean;
  /** ISO-8601 timestamp recorded when the todo was created. */
  createdAt: string;
  /** ISO-8601 timestamp recorded when the todo was completed, or null. */
  completedAt: string | null;
}

/** Selection filter for the visible list. */
export type TodoFilter = "all" | "active" | "completed";

/** Response for listing todos (GET /api/todos). */
export interface ApiListResponse {
  items: Todo[];
}

/** Response for a single-todo mutation (POST/PATCH/DELETE). */
export interface ApiItemResponse {
  item: Todo;
}

/** Error envelope returned with any non-2xx response. */
export interface ApiErrorResponse {
  error: string;
  details?: string;
}

/** Input contract for creating a todo. */
export interface TodoCreateInput {
  title: string;
}

/** Input contract for updating a todo. */
export interface TodoPatchInput {
  completed: boolean;
}

/** Loading lifecycle for the client store. */
export type TodoStatus = "idle" | "loading" | "ready" | "error";

/** JSON-serializable observability snapshot exposed after every render. */
export interface AnvilStateSnapshot {
  draftValue: string;
  filter: TodoFilter;
  totalCount: number;
  activeCount: number;
  completedCount: number;
  titles: string[];
  status: TodoStatus;
  error: string | null;
}

/** Name of the restart affordance action exposed in the UI. */
export type RestartAction = "restart";