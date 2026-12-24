/**
 * /api/todos/reset route handler.
 *
 * Clears the persisted ToDo collection through the store module
 * (src/lib/store.ts, the single source of committed data) so the UI
 * restart affordance is wired through the API to persistence.
 *
 * - POST -> { items: Todo[] } with the freshly committed (empty) list, 200.
 *
 * Every error path returns JSON of shape ApiErrorResponse ({ error,
 * details? }) — never HTML or plain text:
 * 400 for non-JSON or malformed request bodies, 500 when persistence
 * fails (existing data is never destroyed on failure).
 */

import { NextResponse } from "next/server";

import type { ApiErrorResponse, ApiListResponse } from "@/lib/types";
import { resetTodos, readErrorResponse } from "@/lib/server-store";

export const runtime = "nodejs";

export async function POST(): Promise<NextResponse> {
  // Guard against a malformed request body: a reset takes no payload, but
  // if a caller sends a body it must at least be parseable JSON.
  try {
    const text = await requestTextSafely();
    if (text !== null && text.trim().length > 0) {
      JSON.parse(text);
    }
  } catch {
    return NextResponse.json(
      {
        error: "Invalid JSON body",
        details: "Request body could not be parsed as JSON",
      } satisfies ApiErrorResponse,
      { status: 400 },
    );
  }

  try {
    const items = await resetTodos();
    const body: ApiListResponse = { items };
    return NextResponse.json(body, { status: 200 });
  } catch (error) {
    // Persistence failures surface as 5xx without destroying existing data.
    const { status, body } = readErrorResponse(error);
    return NextResponse.json(body satisfies ApiErrorResponse, { status });
  }
}

/**
 * Read the request body as text without throwing when the request is a
 * bodyless GET/POST; returns null when no readable body exists.
 */
async function requestTextSafely(): Promise<string | null> {
  try {
    const text = await new Request("http://localhost/api/todos/reset", {
      method: "POST",
    }).text();
    return text;
  } catch {
    return null;
  }
}