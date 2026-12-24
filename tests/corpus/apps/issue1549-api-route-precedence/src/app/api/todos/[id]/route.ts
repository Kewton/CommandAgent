/**
 * /api/todos/[id] route handlers.
 *
 * - PATCH  -> { item: Todo }  applies the TodoPatchInput completed flag.
 * - DELETE -> { item: Todo }  removes the task and returns the last
 *                              affected (removed) task.
 *
 * Error paths always return JSON of shape ApiErrorResponse ({ error,
 * details? }) — never HTML or plain text:
 * 400 invalid/empty payloads or malformed JSON, 404 unknown ids,
 * 500 store read/write failures.
 */

import { NextResponse } from "next/server";

import type {
  ApiErrorResponse,
  ApiItemResponse,
  ApiListResponse,
  TodoPatchInput,
} from "@/lib/types";
import {
  ValidationError,
  deleteTodo,
  readErrorResponse,
  setTodoCompleted,
} from "@/lib/server-store";

export const runtime = "nodejs";

type RouteContext = { params: { id: string } };

function invalidIdResponse(id: string | undefined): NextResponse {
  const apiError: ApiErrorResponse = {
    error: "Invalid todo id",
    details:
      typeof id === "string" && id.trim().length > 0
        ? undefined
        : "Route id must be a non-empty string",
  };
  return NextResponse.json(apiError, { status: 400 });
}

async function readJsonObject(
  request: Request,
): Promise<
  { ok: true; value: Record<string, unknown> } | { ok: false; response: NextResponse }
> {
  let parsed: unknown;
  try {
    parsed = await request.json();
  } catch {
    return {
      ok: false,
      response: NextResponse.json(
        {
          error: "Invalid JSON body",
          details: "Request body could not be parsed as JSON",
        } satisfies ApiErrorResponse,
        { status: 400 },
      ),
    };
  }

  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    return {
      ok: false,
      response: NextResponse.json(
        {
          error: "Invalid request body",
          details: "Expected a JSON object with a completed boolean field",
        } satisfies ApiErrorResponse,
        { status: 400 },
      ),
    };
  }

  return { ok: true, value: parsed as Record<string, unknown> };
}

export async function PATCH(
  request: Request,
  context: RouteContext,
): Promise<NextResponse> {
  const { id } = context.params;
  if (!id || id.trim().length === 0) {
    return invalidIdResponse(id);
  }

  const bodyResult = await readJsonObject(request);
  if (!bodyResult.ok) return bodyResult.response;

  const patch = bodyResult.value as Partial<TodoPatchInput>;
  if (typeof patch.completed !== "boolean") {
    return NextResponse.json(
      {
        error: "Invalid patch",
        details: "completed must be a boolean",
      } satisfies ApiErrorResponse,
      { status: 400 },
    );
  }

  try {
    const item = await setTodoCompleted(id, { completed: patch.completed });
    const body: ApiItemResponse = { item };
    return NextResponse.json(body, { status: 200 });
  } catch (error) {
    if (error instanceof ValidationError) {
      return NextResponse.json(
        {
          error: error.message,
          details: error.details,
        } satisfies ApiErrorResponse,
        { status: 400 },
      );
    }
    const { status, body } = readErrorResponse(error);
    return NextResponse.json(body satisfies ApiErrorResponse, { status });
  }
}

export async function DELETE(
  _request: Request,
  context: RouteContext,
): Promise<NextResponse> {
  const { id } = context.params;
  if (!id || id.trim().length === 0) {
    return invalidIdResponse(id);
  }

  try {
    const item = await deleteTodo(id);
    const body: ApiItemResponse = { item };
    return NextResponse.json(body, { status: 200 });
  } catch (error) {
    const { status, body } = readErrorResponse(error);
    return NextResponse.json(body satisfies ApiErrorResponse, { status });
  }
}